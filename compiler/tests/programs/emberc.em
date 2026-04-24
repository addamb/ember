// emberc.em — Phase 7 m8: Ember source → bytecode CLI tool.
//
// Routes the source string through the self-hosted parser
// (`selfhost_parser::lex + selfhost_parser::parse_program`) and
// folds its richer AST (EStmt / EBlock / EPat / ETy / EDecl)
// down into an emit-ready shape through a small bridge layer.
// No inline lex/parse — the single source of parser truth is
// selfhost_parser.em.
//
// Input convention: the source must define a `fn main() -> Int
// { ... }`. Its body becomes the program's entry expression, run
// before all other emitted fns. Type definitions are accepted
// and silently dropped — the runtime tracks fields/variants by
// global first-seen index, not by user declarations.
//
// Usage:
//   emberc <input.em> <output.embc>
//   ember-vm <output.embc>

import selfhost_parser

// ═══ Target AST (emberc's emit-ready shape) ══════════════════

type EExpr {
    case EInt(Int)
    case EStr(String)
    case EVar(String)
    case EBin(String, EExpr, EExpr)
    case EIf(EExpr, EExpr, EExpr)
    case ELet(String, EExpr, EExpr)
    case ECall(String, EArgs)
    case ERecordLit(String, EFields)
    case EField(EExpr, String)
    case ESumCtor(String, String, EArgs)
    case EMatch(EExpr, EArms)
    case EClos(String, EExpr)                // param name, body
    case EAssign(String, EExpr)              // `x = expr` — write to
                                             // existing local slot,
                                             // value of expression is
                                             // unit (encoded as Int 0).
    case EArrayLit(EArgs)                    // `[a, b, c]` — emits each
                                             // arg in order, then
                                             // OP_ARRAY_NEW with the
                                             // count. Surface value is
                                             // the array handle.
    case EFor(String, EExpr, EExpr)          // `for var in iter { body }`.
                                             // iter must be Array. Loops
                                             // index 0..len-1, binds
                                             // `var` to each element,
                                             // evaluates body for side
                                             // effect. Surface value is 0.
    case ELetVar(String, EExpr, EExpr)       // `var name = value; body`
                                             // — same as ELet but boxed
                                             // (slot holds an Array of
                                             // length 1). Reads/writes
                                             // go through the box so
                                             // `&name` produces a real
                                             // address that callees can
                                             // mutate through.
    case EBorrow(String)                     // `&name` — push the box
                                             // handle for `name`. If
                                             // `name` isn't boxed (e.g.
                                             // a plain `let`), this
                                             // pushes the raw value
                                             // (best-effort fallback).
    case EDictEmpty                          // `{}` when annotated as
                                             // Dict — emits OP_DICT_NEW
                                             // (33) to allocate a fresh
                                             // empty dict pool entry.
}

type EFields {
    case FldNil
    case FldCons(String, EExpr, EFields)
}

// Arm: variant name, list of payload-binding names (one per
// payload slot, "" for PWild / non-PBind sub-patterns), body
// expression, rest of arms.
type EArms {
    case AmNil
    case AmCons(String, BindList, EExpr, EArms)
}

// One SubPat per payload slot in a variant pattern.
type BindList {
    case BNil
    case BCons(SubPat, BindList)
}

// What each payload slot of a variant pattern contributes:
//   SpBind(n)   — bind the payload to local `n`.
//   SpWild      — no bind, no constraint on the payload.
//   SpStr(s)    — require the payload to equal the string literal
//                  `s` (`.TPunct(".")`, `.TKeyword("fn")`, etc.).
//   SpVariant(v)— require the payload to be the zero-payload
//                  variant named `v` (`.ACons(e, .ANil)`,
//                  `.SLCons(s, .SLNil)`, etc.). Variants with
//                  further sub-patterns aren't supported at this
//                  depth yet; they fall back to SpWild and the
//                  outer arm will match too eagerly.
// Int-literal sub-patterns aren't needed by selfhost_parser and
// aren't modeled here yet.
type SubPat {
    case SpBind(String)
    case SpWild
    case SpStr(String)
    case SpVariant(String)
}

type EArgs {
    case ANil
    case ACons(EExpr, EArgs)
}

type FnDef = {
    name:   String,
    params: Params,
    body:   EExpr,
}

// Params carry per-position inout-ness so the fn-entry env setup
// can mark inout params as boxed (their slot holds a box handle
// passed by the caller via `&name`, not a raw value).
type Params {
    case PNil
    case PCons(String, Bool, Params)   // name, is_inout, rest
}

type FnDefList {
    case FNil
    case FCons(FnDef, FnDefList)
}

type Program = {
    fns:  FnDefList,
    main: EExpr,
}

// ═══ Bridge: selfhost_parser AST → emberc EExpr ═════════════
//
// Folds the two primary shape differences:
//   - `EStmtList` inside `EBlock` → nested `ELet(name, v, body)`,
//     with a trailing `SExpr(e)` becoming the body's final value.
//   - `EVariant(v, args)` (selfhost_parser collapses the type
//     prefix) → `ESumCtor("", v, args)`. The emitter only reads
//     the variant tag via its global table, so the missing type
//     name is fine.
//
// Non-emberc constructs get sensible stand-ins:
//   - `EBool(b)` → `EInt(1)` / `EInt(0)`
//   - `EUnit` → `EInt(0)`
//   - `ENot(e)` → `EBin("==", conv(e), EInt(0))`
//   - `EBorrow(n)` → `EVar(n)` (emberc emits through inout implicitly)
//   - `EDeref(e)` → `conv(e)`                 (ditto)
//   - `SAssign(_, _)` → silently skipped
//
// These approximations are OK given the language subset emberc_v2
// accepts is strictly a subset of what selfhost_parser parses.

fn conv_expr(e: selfhost_parser__EExpr) -> EExpr {
    match e {
        .EInt(n)            => EExpr::EInt(n),
        .EBool(b)           => if b { EExpr::EInt(1) } else { EExpr::EInt(0) },
        .EStr(s)            => EExpr::EStr(s),
        .EUnit              => EExpr::EInt(0),
        .EVar(n)            => EExpr::EVar(n),
        .EBinOp(op, l, r)   => EExpr::EBin(op, conv_expr(l), conv_expr(r)),
        .ENot(inner)        => EExpr::EBin("==", conv_expr(inner), EExpr::EInt(0)),
        // `&name` is now a first-class IR node. emit_expr decides
        // what to push: the box handle (if `name` is in sym_box —
        // a `var`-style let or an inout param) or the raw value
        // (fallback for plain `let` bindings, matching prior
        // best-effort behavior).
        .EBorrow(n)         => EExpr::EBorrow(n),
        // `*x` strips to its inner expression. When `x` is boxed,
        // `EVar(x)` already emits ARRAY_GET — implicit deref.
        // When `x` is a plain int, this wrongly returns the raw
        // value, but native Ember would type-error such code, so
        // it's not worth modeling separately.
        .EDeref(inner)      => conv_expr(inner),
        .EIf(c, t, el)      => EExpr::EIf(conv_expr(c), conv_expr(t), conv_expr(el)),
        .EField(recv, f)    => EExpr::EField(conv_expr(recv), f),
        .ECall(f, args)     => EExpr::ECall(f, conv_args(args)),
        .EVariant(v, args)  => EExpr::ESumCtor("", v, conv_args(args)),
        .ERecordLit(t, fs)  => EExpr::ERecordLit(t, conv_fields(fs)),
        .EMatch(s, arms)    => conv_match(s, arms),
        .EBlock(stmts)      => conv_stmts(stmts),
        .EClos(p, body)     => EExpr::EClos(p, conv_expr(body)),
        // Syntactic constructs selfhost_parser parses but emberc's
        // emit IR doesn't model. Hitting one means the input source
        // uses a feature outside emberc's target subset. Report and
        // substitute `0` so compilation doesn't crash on unknown
        // tags; the resulting bytecode would be wrong semantically
        // but that's a secondary concern to the readable error.
        .EArray(args)       => EExpr::EArrayLit(conv_args(args)),
        .EFor(v, it, body)  => EExpr::EFor(v, conv_expr(it), conv_expr(body)),
        // `{ param in body }` is the same shape as `clos(param) body`
        // — single param, body expression — so route it through
        // emberc's existing closure path. Auto-detected captures
        // work the same for either source form.
        .ELambda(p, body)   => EExpr::EClos(p, conv_expr(body)),
        .ESpawn(_)          => unsupported("spawn"),
    }
}

fn unsupported(what: String) -> EExpr {
    println_str("emberc: unsupported construct: " + what)
    EExpr::EInt(0)
}

fn conv_args(a: selfhost_parser__EArgs) -> EArgs {
    match a {
        .ANil            => EArgs::ANil,
        .ACons(x, rest)  => EArgs::ACons(conv_expr(x), conv_args(rest)),
    }
}

fn conv_fields(f: selfhost_parser__EFields) -> EFields {
    match f {
        .FNil                 => EFields::FldNil,
        .FCons(n, v, rest)    => EFields::FldCons(n, conv_expr(v), conv_fields(rest)),
    }
}

// Top-level `match scrut { … }` conversion. Records take a
// dedicated path because emerc's arm IR is built around sum
// tags — records have none. For a single-arm record-destructure
// `match p { Type { x, y } => body }` we desugar to
//   let __scrut = p
//   let x = __scrut.x
//   let y = __scrut.y
//   body
// which routes through emit_expr's existing EField + ELet
// emission (RECORD_FIELD by name index). Multi-arm record
// matches aren't supported (no test uses them); they fall
// through to the generic sum-style path which won't fire
// correctly but at least doesn't crash.
fn conv_match(scrut: selfhost_parser__EExpr,
              arms: selfhost_parser__EArms) -> EExpr {
    match arms {
        .MCons(pat, body, .MNil) => match pat {
            .PRecord(_, fields) => EExpr::ELet("__scrut",
                conv_expr(scrut),
                build_field_binds(fields, body)),
            _ => EExpr::EMatch(conv_expr(scrut), conv_arms(arms)),
        },
        _ => EExpr::EMatch(conv_expr(scrut), conv_arms(arms)),
    }
}

// Walk the record pattern's bare-field list, generating one
// `let <name> = __scrut.<name>` binding per field, with the
// arm body at the bottom of the chain. Drops anything that
// isn't a PBind (the record-pattern parser only produces
// PBinds today, so this is just defensive).
fn build_field_binds(fields: selfhost_parser__EPatList,
                     body: selfhost_parser__EExpr) -> EExpr {
    match fields {
        .PLNil => conv_expr(body),
        .PLCons(p, rest) => match p {
            .PBind(name) => EExpr::ELet(name,
                EExpr::EField(EExpr::EVar("__scrut"), name),
                build_field_binds(rest, body)),
            _ => build_field_binds(rest, body),
        },
    }
}

fn conv_arms(a: selfhost_parser__EArms) -> EArms {
    match a {
        .MNil => EArms::AmNil,
        .MCons(pat, body, rest) => {
            match pat {
                .PVariant(vname, subs) => {
                    let binds: BindList = conv_binds(subs)
                    EArms::AmCons(vname, binds, conv_expr(body), conv_arms(rest))
                },
                // Non-variant patterns (wild/bind/int/str) aren't
                // emitted by emberc's match lowering. Swallow
                // them into a fake variant arm with no binds
                // so the emitter still produces bytecode that
                // halts-on-no-match via its trap path.
                _ => EArms::AmCons("_", BindList::BNil, conv_expr(body), conv_arms(rest)),
            }
        },
    }
}

// Walk a variant pattern's sub-list into a BindList of SubPats.
// Each slot contributes one SubPat, so payload index alignment is
// preserved regardless of which sub-pattern kinds appear.
fn conv_binds(subs: selfhost_parser__EPatList) -> BindList {
    match subs {
        .PLNil => BindList::BNil,
        .PLCons(p, rest) => {
            let sp: SubPat = match p {
                .PBind(n)    => SubPat::SpBind(n),
                .PWild       => SubPat::SpWild,
                .PStrLit(s)  => SubPat::SpStr(s),
                .PVariant(v, vsubs) => match vsubs {
                    // Zero-payload nested variant: check the tag
                    // and stop. `.ACons(e, .ANil)` works; variants
                    // with their own payloads fall back to SpWild.
                    .PLNil => SubPat::SpVariant(v),
                    _      => SubPat::SpWild,
                },
                _            => SubPat::SpWild,
            }
            BindList::BCons(sp, conv_binds(rest))
        },
    }
}

// Stmt list → expression. Builds a nested ELet chain, with the
// final SExpr becoming the body value. Intermediate SExpr stmts
// get threaded through as `let _ = <e>` so side effects run.
// SAssign turns into an EAssign expression threaded through the
// chain the same way — the assignment runs for its side effect,
// then the rest of the block continues. (`var` mutation only;
// inout-through-call still requires box semantics emberc lacks.)
fn conv_stmts(stmts: selfhost_parser__EStmtList) -> EExpr {
    match stmts {
        .SLNil => EExpr::EInt(0),
        .SLCons(s, rest) => match s {
            // First arg of SLet/SLetAnn is `mutable` (true for `var`,
            // false for `let`). `var` bindings get boxed via ELetVar
            // so they can be addressed with `&` later.
            .SLet(mut1, name, v)         => if mut1 {
                EExpr::ELetVar(name, conv_expr(v), conv_stmts(rest))
            } else {
                EExpr::ELet(name, conv_expr(v), conv_stmts(rest))
            },
            .SLetAnn(mut2, name, ty, v)  => {
                // `var d: Dict<…> = {}` — selfhost_parser parses `{}`
                // as an empty EBlock; without type info emerc would
                // turn that into EInt(0). We DO have the type
                // annotation here, so detect Dict and replace the
                // value with an explicit empty-dict constructor.
                let v_raw: EExpr = if ty_is_dict(ty) && is_empty_block(v) {
                    EExpr::EDictEmpty
                } else {
                    conv_expr(v)
                }
                // `let x: String = v` — emerc's is_str_expr only
                // recognises a hardcoded list of string-returning
                // intrinsics, so a user-fn return gets misclassified
                // and `x + y` lowers to OP_ADD instead of STR_CONCAT.
                // Lean on the type annotation: wrap v as `v + ""` so
                // is_str_expr sees a string-typed EBin and seeds
                // sym_str for the binding. `s + ""` is a runtime
                // no-op for real strings.
                let v_em: EExpr = if ty_is_str(ty) {
                    EExpr::EBin("+", v_raw, EExpr::EStr(""))
                } else {
                    v_raw
                }
                if mut2 {
                    EExpr::ELetVar(name, v_em, conv_stmts(rest))
                } else {
                    EExpr::ELet(name, v_em, conv_stmts(rest))
                }
            },
            .SExpr(e)                    => match rest {
                .SLNil => conv_expr(e),
                _      => EExpr::ELet("_", conv_expr(e), conv_stmts(rest)),
            },
            .SAssign(name, value)        => EExpr::ELet("_",
                EExpr::EAssign(name, conv_expr(value)), conv_stmts(rest)),
        },
    }
}

fn ty_is_dict(t: selfhost_parser__ETy) -> Bool {
    match t {
        .TyNamed(n)   => n == "Dict",
        .TyInout(inner) => ty_is_dict(inner),
        _             => false,
    }
}

fn ty_is_str(t: selfhost_parser__ETy) -> Bool {
    match t {
        .TyNamed(n)   => n == "String",
        .TyInout(inner) => ty_is_str(inner),
        _             => false,
    }
}

fn is_empty_block(e: selfhost_parser__EExpr) -> Bool {
    match e {
        .EBlock(stmts) => match stmts {
            .SLNil => true,
            _      => false,
        },
        _ => false,
    }
}

fn ty_is_inout(t: selfhost_parser__ETy) -> Bool {
    match t {
        .TyInout(_) => true,
        _           => false,
    }
}

fn conv_params(pl: selfhost_parser__EParamList) -> Params {
    match pl {
        .PmNil => Params::PNil,
        .PmCons(p, rest) => Params::PCons(p.name, ty_is_inout(p.ty), conv_params(rest)),
    }
}

// Walk decls: each DFn becomes an emberc FnDef; if the fn name
// is "main", its body is extracted and used as the top-level
// main expression instead of entering the fns list. DType decls
// are skipped — emberc tracks fields / variants by global
// first-seen index at codegen time.
fn conv_decls(decls: selfhost_parser__EDeclList,
              fns: inout FnDefList,
              main: inout EExpr) {
    match decls {
        .DNil => (),
        .DCons(d, rest) => {
            match d {
                .DFn(f) => {
                    let body_ember: EExpr = conv_expr(f.body)
                    if f.name == "main" {
                        main = body_ember
                    } else {
                        let params_em: Params = conv_params(f.params)
                        fns = FnDefList::FCons(
                            FnDef(name: f.name, params: params_em, body: body_ember),
                            *fns)
                    }
                },
                .DType(_) => (),
            }
            conv_decls(rest, &fns, &main)
        },
    }
}

// Reverse the FCons chain so fns emit in source order (conv_decls
// prepends each, so the accumulator comes out reversed).
fn reverse_fns(fs: FnDefList) -> FnDefList {
    reverse_fns_acc(fs, FnDefList::FNil)
}

fn reverse_fns_acc(fs: FnDefList, acc: FnDefList) -> FnDefList {
    match fs {
        .FNil              => acc,
        .FCons(f, rest)    => reverse_fns_acc(rest, FnDefList::FCons(f, acc)),
    }
}

// ─── Emitter ─────────────────────────────────────────────
//
// Per-fn local scope. Call sites patch into fn_pcs after every
// fn body is emitted (two-pass not needed — we record pending
// patches and resolve at the end).

// String-ness check. True when `e` is a String-valued
// expression we can identify from shape or from the symbol
// table of known string-valued let-bindings (`sym_str`).
// Covers `"..."` literals, `str_concat(...)` calls, nested
// string `+`, If whose branches are strings, ELet whose body
// is a string, and EVar(n) when n is known-string in sym_str.
fn is_str_expr(e: EExpr, sym_str: Dict<String, Int>) -> Bool {
    match e {
        .EStr(_)              => true,
        .EVar(n)              => dict_has(sym_str, n),
        .ECall(n, _)          => n == "str_concat" || n == "str_at"
                              || n == "str_sub"    || n == "int_to_str"
                              || n == "read_file"  || n == "array_get_str"
                              || n == "args_get",
        .EBin(op, l, r)       => op == "+"
            && (is_str_expr(l, sym_str) || is_str_expr(r, sym_str)),
        .EIf(_, t, el)        => is_str_expr(t, sym_str) || is_str_expr(el, sym_str),
        .ELet(_, _, body)     => is_str_expr(body, sym_str),
        _                     => false,
    }
}

// Maps a binary-operator symbol to its VM opcode. Returning 0
// (OP_HALT) on an unknown op would silently embed a HALT byte
// into emitted bytecode, so every operator selfhost_parser
// actually uses must be listed here.
fn op_for(sym: String) -> Int {
    if sym == "+"  { 4 }
    else if sym == "-"  { 5 }
    else if sym == "*"  { 6 }
    else if sym == "/"  { 7 }
    else if sym == "<"  { 8 }
    else if sym == ">"  { 9 }
    else if sym == "==" { 10 }
    else if sym == "!=" { 11 }
    else if sym == "<=" { 12 }
    else if sym == ">=" { 13 }
    else if sym == "&&" { 14 }
    else if sym == "||" { 15 }
    else {
        println_str("emberc: unknown operator: " + sym)
        0
    }
}

// Returns the VM opcode for a string/char/int intrinsic call, or 0
// if `name` isn't one. The emit site calls this once per ECall; it's
// a cheap string compare chain since Ember lacks a match-on-String.
fn intrinsic_opcode(name: String) -> Int {
    if name == "str_len"    { 38 }
    else if name == "str_at"     { 39 }
    else if name == "str_sub"    { 40 }
    else if name == "str_to_int" { 41 }
    else if name == "int_to_str" { 42 }
    else if name == "is_alpha"   { 43 }
    else if name == "is_digit"   { 44 }
    else if name == "is_alnum"   { 45 }
    else if name == "is_space"   { 46 }
    else if name == "read_file"  { 47 }
    // Integer-comparison wrappers from the interp FFI. Each maps
    // straight to its operator opcode — same effect as `<` / `<=`
    // / `>` / `>=` would emit, but reachable as a fn name (which
    // is how the older test programs and selfhost_lexer call them).
    else if name == "int_lt"     { 8 }
    else if name == "int_leq"    { 12 }
    else if name == "int_gt"     { 9 }
    else if name == "int_geq"    { 13 }
    // Array introspection / read. The runtime exposes typed
    // accessors `array_get_int` and `array_get_str` for native
    // codegen; in emberc/VM elements are plain i64 handles, so
    // both alias to the same untyped ARRAY_GET.
    else if name == "array_len"     { 49 }
    else if name == "array_get"     { 50 }
    else if name == "array_get_int" { 50 }
    else if name == "array_get_str" { 50 }
    // Dict ops — VM has DICT_INSERT/GET/HAS already; just route
    // the matching fn names so `dict_insert(d, k, v)` etc. work
    // from user code.
    else if name == "dict_insert"   { 34 }
    else if name == "dict_get"      { 35 }
    else if name == "dict_has"      { 36 }
    else if name == "dict_len"      { 37 }
    // Process / IO. write_file pops content, path; args_get pops idx.
    else if name == "write_file"    { 53 }
    else if name == "args_count"    { 54 }
    else if name == "args_get"      { 55 }
    else { 0 }
}

// Slot encoding: a boxed slot is stored as `slot + BOX_OFFSET`
// in `sym`. Anything below the offset is a plain LOAD_LOCAL slot;
// anything at or above is a 1-element-array handle that needs an
// ARRAY_GET to read or ARRAY_SET to write. Threading a separate
// sym_box dict everywhere would touch every emit fn signature;
// the encoding sidesteps the plumbing at the cost of three
// helpers and a mod/div per lookup.
//
// Slots stay well below this in practice (a fn frame has tens of
// slots, never hundreds of thousands).
fn box_offset() -> Int { 1000000 }

fn pack_slot(slot: Int, boxed: Bool) -> Int {
    if boxed { slot + box_offset() } else { slot }
}

fn slot_of(packed: Int) -> Int {
    if packed >= box_offset() { packed - box_offset() } else { packed }
}

fn slot_is_boxed(packed: Int) -> Bool {
    packed >= box_offset()
}

fn params_to_env(params: Params, sym: inout Dict<String, Int>,
                 next: inout Int) {
    match params {
        .PNil => (),
        .PCons(n, is_inout, rest) => {
            dict_insert(&sym, n, pack_slot(*next, is_inout))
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
             sym_str: inout Dict<String, Int>,
             next: inout Int,
             fn_pcs: inout Dict<String, Int>,
             patches_idx: inout Array, patches_name: inout Array,
             strings: inout Array,
             field_tbl: inout Dict<String, Int>,
             field_next: inout Int,
             var_tbl: inout Dict<String, Int>,
             var_next: inout Int,
             args: EArgs) {
    match args {
        .ANil => (),
        .ACons(a, rest) => {
            emit_expr(&code, &sym, &sym_str, &next, &fn_pcs, &patches_idx,
                &patches_name, &strings, &field_tbl, &field_next,
                &var_tbl, &var_next, a)
            emit_args(&code, &sym, &sym_str, &next, &fn_pcs, &patches_idx,
                &patches_name, &strings, &field_tbl, &field_next,
                &var_tbl, &var_next, rest)
        },
    }
}

// `array_push(&arr, ...)` and `array_set(&arr, ...)` need the
// array handle on the stack — but EBorrow on a boxed `var arr`
// pushes the BOX handle, not the array. emit the first arg as
// usual, then add an extra ARRAY_GET 0 if it was an EBorrow on
// a boxed name. Plain (non-boxed) Array vars / let bindings
// already produce the array handle directly.
fn emit_array_mut_arg0(code: inout Array, sym: inout Dict<String, Int>,
                       sym_str: inout Dict<String, Int>,
                       next: inout Int,
                       fn_pcs: inout Dict<String, Int>,
                       patches_idx: inout Array, patches_name: inout Array,
                       strings: inout Array,
                       field_tbl: inout Dict<String, Int>,
                       field_next: inout Int,
                       var_tbl: inout Dict<String, Int>,
                       var_next: inout Int,
                       args: EArgs) {
    match args {
        .ANil => (),
        .ACons(first, _) => match first {
            .EBorrow(name) => {
                let packed: Int = dict_get(*sym, name)
                array_push(&code, 2)            // LOAD_LOCAL slot
                array_push(&code, slot_of(packed))
                if slot_is_boxed(packed) {
                    array_push(&code, 1)        // PUSH_INT 0
                    array_push(&code, 0)
                    array_push(&code, 50)       // ARRAY_GET (deref box)
                }
            },
            _ => emit_expr(&code, &sym, &sym_str, &next, &fn_pcs, &patches_idx,
                    &patches_name, &strings, &field_tbl, &field_next,
                    &var_tbl, &var_next, first),
        },
    }
}

fn emit_array_mut_rest(code: inout Array, sym: inout Dict<String, Int>,
                       sym_str: inout Dict<String, Int>,
                       next: inout Int,
                       fn_pcs: inout Dict<String, Int>,
                       patches_idx: inout Array, patches_name: inout Array,
                       strings: inout Array,
                       field_tbl: inout Dict<String, Int>,
                       field_next: inout Int,
                       var_tbl: inout Dict<String, Int>,
                       var_next: inout Int,
                       args: EArgs) {
    match args {
        .ANil => (),
        .ACons(_, rest) => emit_args(&code, &sym, &sym_str, &next, &fn_pcs,
                &patches_idx, &patches_name, &strings, &field_tbl,
                &field_next, &var_tbl, &var_next, rest),
    }
}

fn intern(strings: inout Array, s: String) -> Int {
    // Dedupe: scan the existing pool for a matching string and
    // return its index if found. Required for the new name-based
    // record access — RECORD_FIELD compares string handles by
    // value, so identical names must have identical handles.
    // Linear scan; the string pool stays small in practice.
    let n: Int = array_len(*strings)
    let found: Int = intern_find(*strings, s, 0, n)
    if found >= 0 {
        found
    } else {
        array_push(&strings, s)
        n
    }
}

fn intern_find(strings: Array, s: String, i: Int, n: Int) -> Int {
    if i >= n { 0 - 1 }
    else if array_get_str(strings, i) == s { i }
    else { intern_find(strings, s, i + 1, n) }
}

fn field_index(tbl: inout Dict<String, Int>, next: inout Int,
               name: String) -> Int {
    if dict_has(*tbl, name) {
        dict_get(*tbl, name)
    } else {
        let idx: Int = *next
        dict_insert(&tbl, name, idx)
        next = *next + 1
        idx
    }
}

fn variant_tag(tbl: inout Dict<String, Int>, next: inout Int,
               name: String) -> Int {
    if dict_has(*tbl, name) {
        dict_get(*tbl, name)
    } else {
        let t: Int = *next
        dict_insert(&tbl, name, t)
        next = *next + 1
        t
    }
}

fn free_vars(e: EExpr, param: String,
             outer_sym: Dict<String, Int>,
             out: inout Array) {
    collect_free(e, param, outer_sym, &out)
}

fn collect_free(e: EExpr, param: String,
                outer_sym: Dict<String, Int>,
                out: inout Array) {
    match e {
        .EInt(_)  => (),
        .EStr(_)  => (),
        .EVar(n)  => {
            if n != param {
                if dict_has(outer_sym, n) {
                    if not_in_array(*out, n) {
                        array_push(&out, n)
                    }
                }
            }
        },
        .EBin(_, l, r) => {
            collect_free(l, param, outer_sym, &out)
            collect_free(r, param, outer_sym, &out)
        },
        .EIf(c, t, el) => {
            collect_free(c, param, outer_sym, &out)
            collect_free(t, param, outer_sym, &out)
            collect_free(el, param, outer_sym, &out)
        },
        .ELet(_, v, body) => {
            collect_free(v, param, outer_sym, &out)
            collect_free(body, param, outer_sym, &out)
        },
        .ECall(name, args) => {
            if name != param {
                if dict_has(outer_sym, name) {
                    if not_in_array(*out, name) {
                        array_push(&out, name)
                    }
                }
            }
            collect_free_args(args, param, outer_sym, &out)
        },
        .ERecordLit(_, flds) => collect_free_fields(flds, param, outer_sym, &out),
        .EField(recv, _)     => collect_free(recv, param, outer_sym, &out),
        .ESumCtor(_, _, args) => collect_free_args(args, param, outer_sym, &out),
        .EMatch(scrut, arms) => {
            collect_free(scrut, param, outer_sym, &out)
            collect_free_arms(arms, param, outer_sym, &out)
        },
        .EClos(_, body) => collect_free(body, param, outer_sym, &out),
        .EAssign(name, value) => {
            // Treat the LHS like an EVar read for capture purposes
            // and recurse into the RHS. Mutating a captured outer
            // var from inside a closure isn't supported by emberc's
            // by-value capture model — the assignment will hit the
            // closure's local copy of the slot — but for in-fn
            // assignments this analyzer never crosses a closure
            // boundary anyway.
            if name != param {
                if dict_has(outer_sym, name) {
                    if not_in_array(*out, name) {
                        array_push(&out, name)
                    }
                }
            }
            collect_free(value, param, outer_sym, &out)
        },
        .EArrayLit(args)     => collect_free_args(args, param, outer_sym, &out),
        .EFor(v, it, body)   => {
            collect_free(it, param, outer_sym, &out)
            // The loop var shadows any outer binding for `body`'s
            // duration. We don't model that here (collect_free is
            // about capturing outer-scope reads); recursing is the
            // safe over-approximation.
            collect_free(body, param, outer_sym, &out)
        },
        .ELetVar(_, v, body) => {
            collect_free(v, param, outer_sym, &out)
            collect_free(body, param, outer_sym, &out)
        },
        .EBorrow(name) => {
            if name != param {
                if dict_has(outer_sym, name) {
                    if not_in_array(*out, name) {
                        array_push(&out, name)
                    }
                }
            }
        },
        .EDictEmpty => (),
    }
}

fn collect_free_args(args: EArgs, param: String,
                     outer_sym: Dict<String, Int>,
                     out: inout Array) {
    match args {
        .ANil => (),
        .ACons(a, rest) => {
            collect_free(a, param, outer_sym, &out)
            collect_free_args(rest, param, outer_sym, &out)
        },
    }
}

fn collect_free_fields(f: EFields, param: String,
                       outer_sym: Dict<String, Int>,
                       out: inout Array) {
    match f {
        .FldNil => (),
        .FldCons(_, v, rest) => {
            collect_free(v, param, outer_sym, &out)
            collect_free_fields(rest, param, outer_sym, &out)
        },
    }
}

fn collect_free_arms(a: EArms, param: String,
                     outer_sym: Dict<String, Int>,
                     out: inout Array) {
    match a {
        .AmNil => (),
        .AmCons(_, _, body, rest) => {
            collect_free(body, param, outer_sym, &out)
            collect_free_arms(rest, param, outer_sym, &out)
        },
    }
}

fn not_in_array(arr: Array, s: String) -> Bool {
    not_in_array_at(arr, s, 0)
}

fn not_in_array_at(arr: Array, s: String, i: Int) -> Bool {
    if i >= array_len(arr) { true }
    else if str_eq_helper(array_get_str(arr, i), s) { false }
    else { not_in_array_at(arr, s, i + 1) }
}

fn str_eq_helper(a: String, b: String) -> Bool { a == b }

fn build_cap_sym(sym: inout Dict<String, Int>, next: inout Int,
                 caps: Array, i: Int, n: Int) {
    if i < n {
        let name: String = array_get_str(caps, i)
        dict_insert(&sym, name, *next)
        next = *next + 1
        build_cap_sym(&sym, &next, caps, i + 1, n)
    }
}

fn seed_body_sym_str(body_sym_str: inout Dict<String, Int>,
                     outer_sym_str: Dict<String, Int>,
                     caps: Array, i: Int, n: Int) {
    if i < n {
        let name: String = array_get_str(caps, i)
        if dict_has(outer_sym_str, name) {
            dict_insert(&body_sym_str, name, 1)
        }
        seed_body_sym_str(&body_sym_str, outer_sym_str, caps, i + 1, n)
    }
}

fn push_capture_loads(code: inout Array, outer_sym: Dict<String, Int>,
                      caps: Array, i: Int, n: Int) {
    if i < n {
        let name: String = array_get_str(caps, i)
        let slot: Int = dict_get(outer_sym, name)
        array_push(&code, 2)                            // LOAD_LOCAL
        array_push(&code, slot)
        push_capture_loads(&code, outer_sym, caps, i + 1, n)
    }
}

fn count_fields(f: EFields) -> Int {
    match f {
        .FldNil              => 0,
        .FldCons(_, _, rest) => 1 + count_fields(rest),
    }
}

fn push_fields_in_order(code: inout Array, sym: inout Dict<String, Int>,
                        sym_str: inout Dict<String, Int>,
                        next: inout Int,
                        fn_pcs: inout Dict<String, Int>,
                        patches_idx: inout Array, patches_name: inout Array,
                        strings: inout Array,
                        field_tbl: inout Dict<String, Int>,
                        field_next: inout Int,
                        var_tbl: inout Dict<String, Int>,
                        var_next: inout Int,
                        f: EFields) {
    match f {
        .FldNil => (),
        .FldCons(name, v, rest) => {
            // Name-based records: push the field name (interned)
            // before the value. RECORD_NEW pops them as
            // (name, value) pairs. The legacy `field_tbl` /
            // `field_index` is kept around but unused for new
            // emissions — name strings are looked up at runtime.
            let lit_idx: Int = intern(&strings, name)
            array_push(&code, 22)               // PUSH_STR
            array_push(&code, lit_idx)
            emit_expr(&code, &sym, &sym_str, &next, &fn_pcs, &patches_idx,
                &patches_name, &strings, &field_tbl, &field_next,
                &var_tbl, &var_next, v)
            push_fields_in_order(&code, &sym, &sym_str, &next, &fn_pcs,
                &patches_idx, &patches_name, &strings,
                &field_tbl, &field_next, &var_tbl, &var_next, rest)
        },
    }
}

fn emit_expr(code: inout Array, sym: inout Dict<String, Int>,
             sym_str: inout Dict<String, Int>,
             next: inout Int,
             fn_pcs: inout Dict<String, Int>,
             patches_idx: inout Array, patches_name: inout Array,
             strings: inout Array,
             field_tbl: inout Dict<String, Int>,
             field_next: inout Int,
             var_tbl: inout Dict<String, Int>,
             var_next: inout Int,
             e: EExpr) {
    match e {
        .EInt(n) => {
            array_push(&code, 1)
            array_push(&code, n)
        },
        .EStr(s) => {
            let idx: Int = intern(&strings, s)
            array_push(&code, 22)
            array_push(&code, idx)
        },
        .EVar(name) => {
            let packed: Int = dict_get(*sym, name)
            let slot: Int = slot_of(packed)
            array_push(&code, 2)            // LOAD_LOCAL
            array_push(&code, slot)
            if slot_is_boxed(packed) {
                // The slot holds a 1-element-array handle; load
                // box[0] to surface the actual value.
                array_push(&code, 1)        // PUSH_INT 0
                array_push(&code, 0)
                array_push(&code, 50)       // OP_ARRAY_GET
            }
        },
        .EBin(op, l, r) => {
            emit_expr(&code, &sym, &sym_str, &next, &fn_pcs, &patches_idx,
                &patches_name, &strings, &field_tbl, &field_next,
                &var_tbl, &var_next, l)
            emit_expr(&code, &sym, &sym_str, &next, &fn_pcs, &patches_idx,
                &patches_name, &strings, &field_tbl, &field_next,
                &var_tbl, &var_next, r)
            if op == "+" && (is_str_expr(l, *sym_str) || is_str_expr(r, *sym_str)) {
                array_push(&code, 23)                   // STR_CONCAT
            } else if op == "==" && (is_str_expr(l, *sym_str) || is_str_expr(r, *sym_str)) {
                array_push(&code, 24)                   // STR_EQ
            } else {
                array_push(&code, op_for(op))
            }
        },
        .EIf(c, t, el) => {
            emit_expr(&code, &sym, &sym_str, &next, &fn_pcs, &patches_idx,
                &patches_name, &strings, &field_tbl, &field_next,
                &var_tbl, &var_next, c)
            array_push(&code, 18)
            let patch_else: Int = array_len(*code)
            array_push(&code, 0)
            emit_expr(&code, &sym, &sym_str, &next, &fn_pcs, &patches_idx,
                &patches_name, &strings, &field_tbl, &field_next,
                &var_tbl, &var_next, t)
            array_push(&code, 17)
            let patch_end: Int = array_len(*code)
            array_push(&code, 0)
            let else_pc: Int = array_len(*code)
            array_set(&code, patch_else, else_pc)
            emit_expr(&code, &sym, &sym_str, &next, &fn_pcs, &patches_idx,
                &patches_name, &strings, &field_tbl, &field_next,
                &var_tbl, &var_next, el)
            let end_pc: Int = array_len(*code)
            array_set(&code, patch_end, end_pc)
        },
        .ELet(name, v, body) => {
            let v_is_str: Bool = is_str_expr(v, *sym_str)
            emit_expr(&code, &sym, &sym_str, &next, &fn_pcs, &patches_idx,
                &patches_name, &strings, &field_tbl, &field_next,
                &var_tbl, &var_next, v)
            let slot: Int = *next
            next = *next + 1
            array_push(&code, 3)
            array_push(&code, slot)
            dict_insert(&sym, name, slot)
            if v_is_str {
                dict_insert(&sym_str, name, 1)
            }
            emit_expr(&code, &sym, &sym_str, &next, &fn_pcs, &patches_idx,
                &patches_name, &strings, &field_tbl, &field_next,
                &var_tbl, &var_next, body)
        },
        .ELetVar(name, v, body) => {
            // `var name = value; body` — allocate a 1-element box,
            // store the initial value into it, and bind the slot
            // to the BOX HANDLE (not the raw value). All subsequent
            // reads of `name` go through ARRAY_GET (see EVar) and
            // writes go through ARRAY_SET (see EAssign). `&name`
            // pushes the box handle directly (see EBorrow).
            let v_is_str: Bool = is_str_expr(v, *sym_str)
            emit_expr(&code, &sym, &sym_str, &next, &fn_pcs, &patches_idx,
                &patches_name, &strings, &field_tbl, &field_next,
                &var_tbl, &var_next, v)
            array_push(&code, 48)               // OP_ARRAY_NEW
            array_push(&code, 1)                // n=1
            let slot: Int = *next
            next = *next + 1
            array_push(&code, 3)                // STORE_LOCAL  (box handle)
            array_push(&code, slot)
            dict_insert(&sym, name, pack_slot(slot, true))
            if v_is_str {
                dict_insert(&sym_str, name, 1)
            }
            emit_expr(&code, &sym, &sym_str, &next, &fn_pcs, &patches_idx,
                &patches_name, &strings, &field_tbl, &field_next,
                &var_tbl, &var_next, body)
        },
        .EBorrow(name) => {
            // Push the slot value directly. For boxed names that's
            // the box handle (the address callees can mutate
            // through). For unboxed names this pushes the raw
            // value — best-effort fallback that matches the prior
            // (pre-inout) treatment of `&name`.
            let packed: Int = dict_get(*sym, name)
            array_push(&code, 2)                // LOAD_LOCAL
            array_push(&code, slot_of(packed))
        },
        .EDictEmpty => {
            // `{}` annotated as Dict — allocate an empty dict pool
            // entry and push its handle.
            array_push(&code, 33)               // OP_DICT_NEW
        },
        .EAssign(name, value) => {
            // `name = value` — leave 0 on the stack so the
            // surrounding `let _ = ...` chain sees a value.
            // Two emit shapes depending on whether `name` is
            // boxed: STORE_LOCAL into the slot directly, or
            // ARRAY_SET on the boxed handle.
            let packed: Int = dict_get(*sym, name)
            let slot: Int = slot_of(packed)
            if slot_is_boxed(packed) {
                array_push(&code, 2)            // LOAD_LOCAL  (box handle)
                array_push(&code, slot)
                array_push(&code, 1)            // PUSH_INT 0  (idx)
                array_push(&code, 0)
                emit_expr(&code, &sym, &sym_str, &next, &fn_pcs, &patches_idx,
                    &patches_name, &strings, &field_tbl, &field_next,
                    &var_tbl, &var_next, value)
                array_push(&code, 51)           // OP_ARRAY_SET
                // ARRAY_SET pushes 0 itself, so no extra unit push.
            } else {
                emit_expr(&code, &sym, &sym_str, &next, &fn_pcs, &patches_idx,
                    &patches_name, &strings, &field_tbl, &field_next,
                    &var_tbl, &var_next, value)
                array_push(&code, 3)            // STORE_LOCAL
                array_push(&code, slot)
                array_push(&code, 1)            // PUSH_INT 0
                array_push(&code, 0)
            }
        },
        .EArrayLit(args) => {
            let n: Int = count_args(args)
            emit_args(&code, &sym, &sym_str, &next, &fn_pcs, &patches_idx,
                &patches_name, &strings, &field_tbl, &field_next,
                &var_tbl, &var_next, args)
            array_push(&code, 48)           // OP_ARRAY_NEW
            array_push(&code, n)
        },
        .EFor(loop_var, iter, body) => {
            // for v in xs { body }  →
            //   eval xs,  STORE arr_slot
            //   PUSH_INT 0,         STORE i_slot
            //   loop_top:
            //     LOAD i_slot, LOAD arr_slot, ARRAY_LEN, LT
            //     JMP_IF_FALSE loop_end
            //     LOAD arr_slot, LOAD i_slot, ARRAY_GET
            //     STORE v_slot
            //     <body> (pop its result)
            //     LOAD i_slot, PUSH_INT 1, ADD, STORE i_slot
            //     JMP loop_top
            //   loop_end:
            //   PUSH_INT 0  // for-expression's surface value (unit)
            emit_expr(&code, &sym, &sym_str, &next, &fn_pcs, &patches_idx,
                &patches_name, &strings, &field_tbl, &field_next,
                &var_tbl, &var_next, iter)
            let arr_slot: Int = *next
            next = *next + 1
            array_push(&code, 3)            // STORE arr_slot
            array_push(&code, arr_slot)
            let i_slot: Int = *next
            next = *next + 1
            array_push(&code, 1)            // PUSH_INT 0
            array_push(&code, 0)
            array_push(&code, 3)            // STORE i_slot
            array_push(&code, i_slot)
            let v_slot: Int = *next
            next = *next + 1
            dict_insert(&sym, loop_var, v_slot)

            let loop_top: Int = array_len(*code)
            array_push(&code, 2)            // LOAD i_slot
            array_push(&code, i_slot)
            array_push(&code, 2)            // LOAD arr_slot
            array_push(&code, arr_slot)
            array_push(&code, 49)           // ARRAY_LEN
            array_push(&code, 8)            // LT
            array_push(&code, 18)           // JMP_IF_FALSE loop_end
            let patch_end: Int = array_len(*code)
            array_push(&code, 0)

            array_push(&code, 2)            // LOAD arr_slot
            array_push(&code, arr_slot)
            array_push(&code, 2)            // LOAD i_slot
            array_push(&code, i_slot)
            array_push(&code, 50)           // ARRAY_GET
            array_push(&code, 3)            // STORE v_slot
            array_push(&code, v_slot)

            emit_expr(&code, &sym, &sym_str, &next, &fn_pcs, &patches_idx,
                &patches_name, &strings, &field_tbl, &field_next,
                &var_tbl, &var_next, body)
            // Body produced a stack value we don't care about
            // (loops are statement-shaped). Pop via STORE-discard:
            // store into a scratch slot we won't reuse.
            let scratch: Int = *next
            next = *next + 1
            array_push(&code, 3)            // STORE scratch
            array_push(&code, scratch)

            array_push(&code, 2)            // LOAD i_slot
            array_push(&code, i_slot)
            array_push(&code, 1)            // PUSH_INT 1
            array_push(&code, 1)
            array_push(&code, 4)            // ADD
            array_push(&code, 3)            // STORE i_slot
            array_push(&code, i_slot)

            array_push(&code, 17)           // JMP loop_top
            array_push(&code, loop_top)

            let loop_end: Int = array_len(*code)
            array_set(&code, patch_end, loop_end)

            array_push(&code, 1)            // PUSH_INT 0 (for's surface value)
            array_push(&code, 0)
        },
        .ECall(name, args) => {
            if name == "println" || name == "println_str" {
                emit_args(&code, &sym, &sym_str, &next, &fn_pcs, &patches_idx,
                    &patches_name, &strings, &field_tbl, &field_next,
                    &var_tbl, &var_next, args)
                array_push(&code, 25)
                array_push(&code, 1)
                array_push(&code, 0)
            } else if name == "array_new" {
                // `array_new(<hint>)` — evaluate the hint for side
                // effects but discard it; the VM's OP_ARRAY_NEW with
                // count=0 produces an empty pool entry. Easiest way
                // to discard the hint is to NOT emit it: we don't
                // need the value, only the side effect, and the
                // user passes a literal int in practice.
                array_push(&code, 48)           // OP_ARRAY_NEW
                array_push(&code, 0)            // n = 0 → empty array
            } else if name == "array_push" {
                // `array_push(&arr, val)` — first arg is &name; the
                // box's slot already holds the array handle, but
                // emitting EBorrow would push the BOX HANDLE, not
                // the array. ARRAY_PUSH wants the array. Special-
                // case: detect EBorrow first arg, deref through
                // the box, then push the value.
                emit_array_mut_arg0(&code, &sym, &sym_str, &next, &fn_pcs,
                    &patches_idx, &patches_name, &strings, &field_tbl,
                    &field_next, &var_tbl, &var_next, args)
                emit_array_mut_rest(&code, &sym, &sym_str, &next, &fn_pcs,
                    &patches_idx, &patches_name, &strings, &field_tbl,
                    &field_next, &var_tbl, &var_next, args)
                array_push(&code, 52)           // OP_ARRAY_PUSH
            } else if name == "array_set" {
                // `array_set(&arr, idx, val)` — same shape as
                // array_push: deref the &arr through its box,
                // then idx and val.
                emit_array_mut_arg0(&code, &sym, &sym_str, &next, &fn_pcs,
                    &patches_idx, &patches_name, &strings, &field_tbl,
                    &field_next, &var_tbl, &var_next, args)
                emit_array_mut_rest(&code, &sym, &sym_str, &next, &fn_pcs,
                    &patches_idx, &patches_name, &strings, &field_tbl,
                    &field_next, &var_tbl, &var_next, args)
                array_push(&code, 51)           // OP_ARRAY_SET
            } else if name == "dict_insert" {
                // `dict_insert(&d, k, v)` — same box-deref pattern
                // as array_push.
                emit_array_mut_arg0(&code, &sym, &sym_str, &next, &fn_pcs,
                    &patches_idx, &patches_name, &strings, &field_tbl,
                    &field_next, &var_tbl, &var_next, args)
                emit_array_mut_rest(&code, &sym, &sym_str, &next, &fn_pcs,
                    &patches_idx, &patches_name, &strings, &field_tbl,
                    &field_next, &var_tbl, &var_next, args)
                array_push(&code, 34)           // OP_DICT_INSERT
            } else if name == "println_int" {
                // Same shape as println: pop arg, print, push 0
                // (so `let _ = println_int(n)` lands a value).
                emit_args(&code, &sym, &sym_str, &next, &fn_pcs, &patches_idx,
                    &patches_name, &strings, &field_tbl, &field_next,
                    &var_tbl, &var_next, args)
                array_push(&code, 21)           // OP_PRINT (Int)
                array_push(&code, 1)            // PUSH_INT
                array_push(&code, 0)
            } else if name == "str_concat" {
                emit_args(&code, &sym, &sym_str, &next, &fn_pcs, &patches_idx,
                    &patches_name, &strings, &field_tbl, &field_next,
                    &var_tbl, &var_next, args)
                array_push(&code, 23)
            } else if name == "str_eq" {
                emit_args(&code, &sym, &sym_str, &next, &fn_pcs, &patches_idx,
                    &patches_name, &strings, &field_tbl, &field_next,
                    &var_tbl, &var_next, args)
                array_push(&code, 24)
            } else if intrinsic_opcode(name) > 0 {
                // String / char / int intrinsics (m9). Each emits its
                // args in order, then a single opcode that pops them
                // and pushes the single result. Opcode numbers match
                // vm.rs OP_STR_LEN..OP_IS_SPACE (38..46).
                emit_args(&code, &sym, &sym_str, &next, &fn_pcs, &patches_idx,
                    &patches_name, &strings, &field_tbl, &field_next,
                    &var_tbl, &var_next, args)
                array_push(&code, intrinsic_opcode(name))
            } else if dict_has(*sym, name) {
                let n_args: Int = count_args(args)
                emit_args(&code, &sym, &sym_str, &next, &fn_pcs, &patches_idx,
                    &patches_name, &strings, &field_tbl, &field_next,
                    &var_tbl, &var_next, args)
                // Closure call: load the local that holds the closure
                // handle. Pass through slot_of to handle the (rare)
                // case of a closure stored in a boxed `var`.
                let slot: Int = slot_of(dict_get(*sym, name))
                array_push(&code, 2)
                array_push(&code, slot)
                array_push(&code, 32)
                array_push(&code, n_args)
                array_push(&code, 0)
            } else {
                let n_args: Int = count_args(args)
                emit_args(&code, &sym, &sym_str, &next, &fn_pcs, &patches_idx,
                    &patches_name, &strings, &field_tbl, &field_next,
                    &var_tbl, &var_next, args)
                array_push(&code, 19)
                let patch: Int = array_len(*code)
                array_push(&code, 0)
                array_push(&patches_idx, patch)
                array_push(&patches_name, name)
                array_push(&code, n_args)
                array_push(&code, n_args)
            }
        },
        .ERecordLit(_ty, flds) => {
            let n: Int = count_fields(flds)
            push_fields_in_order(&code, &sym, &sym_str, &next, &fn_pcs,
                &patches_idx, &patches_name, &strings,
                &field_tbl, &field_next, &var_tbl, &var_next, flds)
            array_push(&code, 56)               // OP_RECORD_NEW_NAMED
            array_push(&code, n)
        },
        .EField(recv, fname) => {
            // Name-based record access via OP_RECORD_FIELD_NAMED (57).
            // Push receiver, push field-name handle, look up by
            // name. The previous positional scheme broke when
            // multiple record types shared field names. Old
            // positional opcodes (26/27) still handle hand-coded
            // bytecode in the test corpus.
            emit_expr(&code, &sym, &sym_str, &next, &fn_pcs, &patches_idx,
                &patches_name, &strings, &field_tbl, &field_next,
                &var_tbl, &var_next, recv)
            let lit_idx: Int = intern(&strings, fname)
            array_push(&code, 22)               // PUSH_STR
            array_push(&code, lit_idx)
            array_push(&code, 57)               // OP_RECORD_FIELD_NAMED
        },
        .ESumCtor(_ty, variant, args) => {
            let tag: Int = variant_tag(&var_tbl, &var_next, variant)
            let n: Int = count_args(args)
            array_push(&code, 1)
            array_push(&code, tag)
            emit_args(&code, &sym, &sym_str, &next, &fn_pcs, &patches_idx,
                &patches_name, &strings, &field_tbl, &field_next,
                &var_tbl, &var_next, args)
            array_push(&code, 28)
            array_push(&code, n)
        },
        .EClos(param, body) => {
            var caps: Array = array_new(3)
            collect_free(body, param, *sym, &caps)
            let n_caps: Int = array_len(caps)

            array_push(&code, 17)
            let patch_skip: Int = array_len(*code)
            array_push(&code, 0)

            let body_pc: Int = array_len(*code)
            var body_sym: Dict<String, Int> = {}
            var body_sym_str: Dict<String, Int> = {}
            var body_next: Int = 0
            build_cap_sym(&body_sym, &body_next, caps, 0, n_caps)
            seed_body_sym_str(&body_sym_str, *sym_str, caps, 0, n_caps)
            dict_insert(&body_sym, param, body_next)
            body_next = body_next + 1
            emit_expr(&code, &body_sym, &body_sym_str, &body_next, &fn_pcs,
                &patches_idx, &patches_name, &strings,
                &field_tbl, &field_next, &var_tbl, &var_next, body)
            array_push(&code, 20)

            let after_pc: Int = array_len(*code)
            array_set(&code, patch_skip, after_pc)

            array_push(&code, 1)
            array_push(&code, body_pc)
            push_capture_loads(&code, *sym, caps, 0, n_caps)
            array_push(&code, 31)
            array_push(&code, n_caps)
        },
        .EMatch(scrut, arms) => {
            emit_expr(&code, &sym, &sym_str, &next, &fn_pcs, &patches_idx,
                &patches_name, &strings, &field_tbl, &field_next,
                &var_tbl, &var_next, scrut)
            let scrut_slot: Int = *next
            next = *next + 1
            array_push(&code, 3)
            array_push(&code, scrut_slot)
            var end_patches: Array = array_new(0)
            emit_arms(&code, &sym, &sym_str, &next, &fn_pcs, &patches_idx,
                &patches_name, &strings, &field_tbl, &field_next,
                &var_tbl, &var_next, scrut_slot,
                &end_patches, arms)
            array_push(&code, 1)
            array_push(&code, 0 - 1)
            let end_pc: Int = array_len(*code)
            patch_jumps(&code, end_patches, 0, array_len(end_patches), end_pc)
        },
    }
}

fn emit_arms(code: inout Array, sym: inout Dict<String, Int>,
             sym_str: inout Dict<String, Int>,
             next: inout Int,
             fn_pcs: inout Dict<String, Int>,
             patches_idx: inout Array, patches_name: inout Array,
             strings: inout Array,
             field_tbl: inout Dict<String, Int>,
             field_next: inout Int,
             var_tbl: inout Dict<String, Int>,
             var_next: inout Int,
             scrut_slot: Int,
             end_patches: inout Array,
             arms: EArms) {
    match arms {
        .AmNil => (),
        .AmCons(variant, binds, body, rest) => {
            // variant "_" is conv_arms' sentinel for a wildcard arm
            // (PWild / PBind / PIntLit / PStrLit). Wildcard arms match
            // unconditionally — emit the body without a tag test, skip
            // the "next arm" patch, and skip the remaining arms since
            // they're dead code after a catch-all.
            if variant == "_" {
                emit_expr(&code, &sym, &sym_str, &next, &fn_pcs, &patches_idx,
                    &patches_name, &strings, &field_tbl, &field_next,
                    &var_tbl, &var_next, body)
                array_push(&code, 17)
                let patch_end: Int = array_len(*code)
                array_push(&code, 0)
                array_push(&end_patches, patch_end)
            } else {
                let tag: Int = variant_tag(&var_tbl, &var_next, variant)
                array_push(&code, 2)
                array_push(&code, scrut_slot)
                array_push(&code, 29)
                array_push(&code, 1)
                array_push(&code, tag)
                array_push(&code, 10)
                array_push(&code, 18)
                // miss_patches accumulates every JMP_IF_FALSE that
                // skips this arm: the tag check + every SpStr literal
                // check inside emit_bind_loads. All get patched to the
                // same "next arm" pc once the body is emitted.
                var miss_patches: Array = array_new(0)
                let patch_tag: Int = array_len(*code)
                array_push(&code, 0)
                array_push(&miss_patches, patch_tag)
                emit_bind_loads(&code, &sym, &sym_str, &next, &strings,
                    &var_tbl, &var_next, &miss_patches,
                    scrut_slot, binds, 0)
                emit_expr(&code, &sym, &sym_str, &next, &fn_pcs, &patches_idx,
                    &patches_name, &strings, &field_tbl, &field_next,
                    &var_tbl, &var_next, body)
                array_push(&code, 17)
                let patch_end: Int = array_len(*code)
                array_push(&code, 0)
                array_push(&end_patches, patch_end)
                let next_pc: Int = array_len(*code)
                patch_jumps(&code, miss_patches, 0, array_len(miss_patches), next_pc)
                emit_arms(&code, &sym, &sym_str, &next, &fn_pcs, &patches_idx,
                    &patches_name, &strings, &field_tbl, &field_next,
                    &var_tbl, &var_next, scrut_slot,
                    &end_patches, rest)
            }
        },
    }
}

// Walk `binds` and emit the per-payload code for one variant arm:
//   SpBind(n) → LOAD scrut_slot, SUM_FIELD idx, STORE fresh slot,
//               register `n` in sym.
//   SpWild    → nothing (advance idx only).
//   SpStr(s)  → LOAD scrut_slot, SUM_FIELD idx, PUSH_STR intern(s),
//               STR_EQ, JMP_IF_FALSE → added to miss_patches (gets
//               patched to the "next arm" pc by the caller).
// Allocates one fresh local slot per SpBind. Slots are not reclaimed
// across arms; `next` advances monotonically, which grows the fn's
// frame but stays correct without a liveness pass.
fn emit_bind_loads(code: inout Array, sym: inout Dict<String, Int>,
                   sym_str: inout Dict<String, Int>,
                   next: inout Int,
                   strings: inout Array,
                   var_tbl: inout Dict<String, Int>,
                   var_next: inout Int,
                   miss_patches: inout Array,
                   scrut_slot: Int,
                   binds: BindList, idx: Int) {
    match binds {
        .BNil => (),
        .BCons(sp, rest) => {
            match sp {
                .SpBind(name) => {
                    let slot: Int = *next
                    next = *next + 1
                    array_push(&code, 2)            // LOAD_LOCAL
                    array_push(&code, scrut_slot)
                    array_push(&code, 30)           // SUM_FIELD
                    array_push(&code, idx)
                    array_push(&code, 3)            // STORE_LOCAL
                    array_push(&code, slot)
                    dict_insert(&sym, name, slot)
                    // Heuristic: every match-bound name goes into
                    // sym_str. Without type info, we optimistically
                    // assume binds are strings so that `bind == lit`
                    // lowers to STR_EQ rather than int-EQ on handles.
                    // Safe for selfhost_parser (its int-bind usage
                    // doesn't hit == or + directly between binds).
                    dict_insert(&sym_str, name, 1)
                },
                .SpWild => (),
                .SpStr(lit) => {
                    let lit_idx: Int = intern(&strings, lit)
                    array_push(&code, 2)            // LOAD_LOCAL
                    array_push(&code, scrut_slot)
                    array_push(&code, 30)           // SUM_FIELD
                    array_push(&code, idx)
                    array_push(&code, 22)           // PUSH_STR
                    array_push(&code, lit_idx)
                    array_push(&code, 24)           // STR_EQ
                    array_push(&code, 18)           // JMP_IF_FALSE
                    let patch_str: Int = array_len(*code)
                    array_push(&code, 0)
                    array_push(&miss_patches, patch_str)
                },
                .SpVariant(vname) => {
                    let vtag: Int = variant_tag(&var_tbl, &var_next, vname)
                    array_push(&code, 2)            // LOAD_LOCAL
                    array_push(&code, scrut_slot)
                    array_push(&code, 30)           // SUM_FIELD
                    array_push(&code, idx)
                    array_push(&code, 29)           // SUM_TAG
                    array_push(&code, 1)            // PUSH_INT
                    array_push(&code, vtag)
                    array_push(&code, 10)           // EQ
                    array_push(&code, 18)           // JMP_IF_FALSE
                    let patch_var: Int = array_len(*code)
                    array_push(&code, 0)
                    array_push(&miss_patches, patch_var)
                },
            }
            emit_bind_loads(&code, &sym, &sym_str, &next, &strings,
                &var_tbl, &var_next, &miss_patches,
                scrut_slot, rest, idx + 1)
        },
    }
}

fn patch_jumps(code: inout Array, patches: Array,
               i: Int, n: Int, target: Int) {
    if i < n {
        let p: Int = array_get_int(patches, i)
        array_set(&code, p, target)
        patch_jumps(&code, patches, i + 1, n, target)
    }
}

fn emit_fn(code: inout Array,
           fn_pcs: inout Dict<String, Int>,
           patches_idx: inout Array, patches_name: inout Array,
           strings: inout Array,
           field_tbl: inout Dict<String, Int>,
           field_next: inout Int,
           var_tbl: inout Dict<String, Int>,
           var_next: inout Int,
           def: FnDef) {
    let pc: Int = array_len(*code)
    dict_insert(&fn_pcs, def.name, pc)
    var sym: Dict<String, Int> = {}
    var sym_str: Dict<String, Int> = {}
    var next: Int = 0
    params_to_env(def.params, &sym, &next)
    emit_expr(&code, &sym, &sym_str, &next, &fn_pcs, &patches_idx,
        &patches_name, &strings, &field_tbl, &field_next,
        &var_tbl, &var_next, def.body)
    array_push(&code, 20)
}

fn emit_fn_list(code: inout Array,
                fn_pcs: inout Dict<String, Int>,
                patches_idx: inout Array, patches_name: inout Array,
                strings: inout Array,
                field_tbl: inout Dict<String, Int>,
                field_next: inout Int,
                var_tbl: inout Dict<String, Int>,
                var_next: inout Int,
                fns: FnDefList) {
    match fns {
        .FNil => (),
        .FCons(f, rest) => {
            emit_fn(&code, &fn_pcs, &patches_idx, &patches_name,
                &strings, &field_tbl, &field_next,
                &var_tbl, &var_next, f)
            emit_fn_list(&code, &fn_pcs, &patches_idx, &patches_name,
                &strings, &field_tbl, &field_next,
                &var_tbl, &var_next, rest)
        },
    }
}

fn resolve_one(code: inout Array, fn_pcs: Dict<String, Int>,
               patches_idx: Array, patches_name: Array,
               errors: inout Int,
               i: Int, n: Int) {
    if i < n {
        let idx: Int = array_get_int(patches_idx, i)
        let name: String = array_get_str(patches_name, i)
        if dict_has(fn_pcs, name) {
            let pc: Int = dict_get(fn_pcs, name)
            array_set(&code, idx, pc)
        } else {
            // Missing name: leaving pc=0 would jump to entry and
            // loop forever at runtime. Count it as an emberc error
            // so compile_source bails without writing bytecode.
            println_str("emberc: undefined function: " + name)
            errors = *errors + 1
        }
        resolve_one(&code, fn_pcs, patches_idx, patches_name, &errors, i + 1, n)
    }
}

fn serialize(strings: Array, code: Array,
             entry_pc: Int, locals_hint: Int) -> String {
    let n_strings: Int = array_len(strings)
    var s: String = int_to_str(n_strings) + "\n"
    emit_strings(&s, strings, 0, n_strings)
    s = s + int_to_str(entry_pc) + "\n"
        + int_to_str(locals_hint) + "\n"
    emit_lines(&s, code, 0, array_len(code))
    s
}

fn emit_strings(s: inout String, strings: Array, i: Int, n: Int) {
    if i < n {
        let lit: String = array_get_str(strings, i)
        // The bytecode file is line-delimited, so any newline or
        // backslash inside a literal must be re-escaped to keep
        // each pool entry on its own line. The VM unescapes when
        // it reads the file.
        let esc: String = escape_for_bytecode(lit, 0, "")
        s = *s + esc + "\n"
        emit_strings(&s, strings, i + 1, n)
    }
}

fn escape_for_bytecode(s: String, i: Int, acc: String) -> String {
    if i >= str_len(s) {
        acc
    } else {
        let c = str_at(s, i)
        let out: String =
            if c == "\\" { "\\\\" }
            else if c == "\n" { "\\n" }
            else if c == "\r" { "\\r" }
            else if c == "\t" { "\\t" }
            else { c }
        escape_for_bytecode(s, i + 1, acc + out)
    }
}

fn emit_lines(s: inout String, code: Array, i: Int, n: Int) {
    if i < n {
        let x: Int = array_get_int(code, i)
        s = *s + int_to_str(x) + "\n"
        emit_lines(&s, code, i + 1, n)
    }
}

// ═══ Module imports ═════════════════════════════════════════
//
// `import X` lines in the source are read at compile time. emberc
// scans the raw source for them line-by-line, reads each
// `<dir>/X.em` (relative to the input file's directory), parses
// it via the same selfhost_parser, and merges its decls with the
// main file's. After conv we walk the IR and rewrite any
// `EVariant("name", args)` whose `name` is a known fn — that's
// what selfhost_parser produces for `mod::name(args)` calls,
// which without rewriting would emit a SUM_NEW instead of a fn
// call.

fn dir_of(path: String) -> String {
    let last: Int = find_last_slash(path, 0, 0 - 1)
    if last < 0 { "" } else { str_sub(path, 0, last + 1) }
}

fn find_last_slash(path: String, i: Int, last: Int) -> Int {
    if i >= str_len(path) { last }
    else if str_at(path, i) == "/" { find_last_slash(path, i + 1, i) }
    else { find_last_slash(path, i + 1, last) }
}

fn find_nl(src: String, pos: Int) -> Int {
    if pos >= str_len(src) { pos }
    else if str_at(src, pos) == "\n" { pos }
    else { find_nl(src, pos + 1) }
}

// Walk source line by line, push any `import <name>` argument
// onto `out`. Skip leading whitespace before "import" so an
// indented import still gets picked up; trim trailing
// whitespace from the name.
fn scan_imports(src: String, pos: Int, out: inout Array) {
    if pos < str_len(src) {
        let line_end: Int = find_nl(src, pos)
        let start: Int = skip_spaces(src, pos, line_end)
        if start + 7 <= line_end && str_sub(src, start, start + 7) == "import " {
            let raw_end: Int = trim_trailing_spaces(src, start + 7, line_end)
            if raw_end > start + 7 {
                array_push(&out, str_sub(src, start + 7, raw_end))
            }
        }
        if line_end < str_len(src) {
            scan_imports(src, line_end + 1, &out)
        }
    }
}

fn skip_spaces(src: String, pos: Int, end: Int) -> Int {
    if pos >= end { pos }
    else if str_at(src, pos) == " " || str_at(src, pos) == "\t" {
        skip_spaces(src, pos + 1, end)
    } else { pos }
}

fn trim_trailing_spaces(src: String, start: Int, end: Int) -> Int {
    if end <= start { start }
    else if str_at(src, end - 1) == " " || str_at(src, end - 1) == "\t" || str_at(src, end - 1) == "\r" {
        trim_trailing_spaces(src, start, end - 1)
    } else { end }
}

// Walk a decl chain (from the main file or an imported one) and
// add every fn name to `names`. Drives the post-conv rewrite
// that distinguishes fn calls from variant constructors when the
// source uses `mod::name(args)` syntax.
fn collect_fn_names(decls: selfhost_parser__EDeclList,
                    names: inout Dict<String, Int>) {
    match decls {
        .DNil => (),
        .DCons(d, rest) => {
            match d {
                .DFn(f) => dict_insert(&names, f.name, 1),
                .DType(_) => (),
            }
            collect_fn_names(rest, &names)
        },
    }
}

// Read+parse+conv one imported file. The imported decls flow
// into the same fns_acc as the main file, so cross-module fn
// calls resolve via the shared fn_pcs / patches mechanism.
// `main_expr` is left untouched: imported modules don't define
// `main`, and conv_decls only writes main_expr when it sees
// a `DFn` named "main".
fn process_import(path: String,
                  fns_acc: inout FnDefList,
                  main_expr: inout EExpr,
                  fn_names: inout Dict<String, Int>) {
    let src: String = read_file(path)
    if str_len(src) == 0 {
        println_str("emberc: import: read failed: " + path)
    } else {
        let toks = selfhost_parser::lex(src, 0)
        match selfhost_parser::parse_program(toks) {
            .ProgOk(decls, _) => {
                collect_fn_names(decls, &fn_names)
                conv_decls(decls, &fns_acc, &main_expr)
            },
            .ProgErr(m) => {
                println_str("emberc: import parse error in " + path + ": " + m)
            },
        }
    }
}

fn process_imports_loop(imports: Array, dir: String, i: Int, n: Int,
                        fns_acc: inout FnDefList,
                        main_expr: inout EExpr,
                        fn_names: inout Dict<String, Int>) {
    if i < n {
        let name: String = array_get_str(imports, i)
        let path: String = dir + name + ".em"
        process_import(path, &fns_acc, &main_expr, &fn_names)
        process_imports_loop(imports, dir, i + 1, n, &fns_acc, &main_expr, &fn_names)
    }
}

// ═══ Post-conv rewrite: variant ctor → fn call ═══════════════
// selfhost_parser parses `mod::name(args)` as a 3-segment
// qualified variant, collapsing to EVariant("name", args). For
// names that turn out to be fn defs (rather than sum variants),
// we rewrite to ECall after conv so emit emits OP_CALL with a
// patch instead of OP_SUM_NEW.

fn fix_calls(e: EExpr, fns: Dict<String, Int>) -> EExpr {
    match e {
        .EInt(n)            => EExpr::EInt(n),
        .EStr(s)            => EExpr::EStr(s),
        .EVar(n)            => EExpr::EVar(n),
        .EBin(op, l, r)     => EExpr::EBin(op, fix_calls(l, fns), fix_calls(r, fns)),
        .EIf(c, t, el)      => EExpr::EIf(fix_calls(c, fns), fix_calls(t, fns), fix_calls(el, fns)),
        .ELet(n, v, b)      => EExpr::ELet(n, fix_calls(v, fns), fix_calls(b, fns)),
        .ECall(n, args)     => EExpr::ECall(n, fix_calls_args(args, fns)),
        .ERecordLit(t, fl)  => EExpr::ERecordLit(t, fix_calls_fields(fl, fns)),
        .EField(e2, f)      => EExpr::EField(fix_calls(e2, fns), f),
        .ESumCtor(t, v, args) => {
            if dict_has(fns, v) {
                EExpr::ECall(v, fix_calls_args(args, fns))
            } else {
                EExpr::ESumCtor(t, v, fix_calls_args(args, fns))
            }
        },
        .EMatch(s, arms)    => EExpr::EMatch(fix_calls(s, fns), fix_calls_arms(arms, fns)),
        .EClos(p, b)        => EExpr::EClos(p, fix_calls(b, fns)),
        .EAssign(n, v)      => EExpr::EAssign(n, fix_calls(v, fns)),
        .EArrayLit(args)    => EExpr::EArrayLit(fix_calls_args(args, fns)),
        .EFor(v, it, b)     => EExpr::EFor(v, fix_calls(it, fns), fix_calls(b, fns)),
        .ELetVar(n, v, b)   => EExpr::ELetVar(n, fix_calls(v, fns), fix_calls(b, fns)),
        .EBorrow(n)         => EExpr::EBorrow(n),
        .EDictEmpty         => EExpr::EDictEmpty,
    }
}

fn fix_calls_args(a: EArgs, fns: Dict<String, Int>) -> EArgs {
    match a {
        .ANil => EArgs::ANil,
        .ACons(x, rest) => EArgs::ACons(fix_calls(x, fns), fix_calls_args(rest, fns)),
    }
}

fn fix_calls_fields(fl: EFields, fns: Dict<String, Int>) -> EFields {
    match fl {
        .FldNil => EFields::FldNil,
        .FldCons(n, v, rest) => EFields::FldCons(n, fix_calls(v, fns), fix_calls_fields(rest, fns)),
    }
}

fn fix_calls_arms(a: EArms, fns: Dict<String, Int>) -> EArms {
    match a {
        .AmNil => EArms::AmNil,
        .AmCons(v, binds, body, rest) => EArms::AmCons(v, binds, fix_calls(body, fns), fix_calls_arms(rest, fns)),
    }
}

fn fix_calls_fns(fl: FnDefList, fns: Dict<String, Int>) -> FnDefList {
    match fl {
        .FNil => FnDefList::FNil,
        .FCons(f, rest) => FnDefList::FCons(
            FnDef(name: f.name, params: f.params, body: fix_calls(f.body, fns)),
            fix_calls_fns(rest, fns)),
    }
}

fn compile_source(source: String, dir: String) -> String {
    let tokens = selfhost_parser::lex(source, 0)
    var fns_acc: FnDefList = FnDefList::FNil
    var main_expr: EExpr = EExpr::EInt(0)
    var fn_names: Dict<String, Int> = {}
    match selfhost_parser::parse_program(tokens) {
        .ProgOk(decls, _) => {
            // Resolve `import X` lines from the source. Each
            // imported file is read+parsed+conv'd separately,
            // and its DFn decls land in the same fns_acc, so
            // cross-module fn calls resolve via the shared
            // patches mechanism. Imports are processed first
            // so their fns are visible when the main file's
            // body is conv'd.
            var imports: Array = array_new(3)
            scan_imports(source, 0, &imports)
            let n_imp: Int = array_len(imports)
            process_imports_loop(imports, dir, 0, n_imp,
                &fns_acc, &main_expr, &fn_names)
            collect_fn_names(decls, &fn_names)
            conv_decls(decls, &fns_acc, &main_expr)
        },
        .ProgErr(msg) => {
            println_str("parse error: " + msg)
        },
    }
    let raw_fns: FnDefList = reverse_fns(fns_acc)
    // Post-conv: rewrite variant-shaped fn calls now that we know
    // every fn name across main + imports.
    let fixed_main: EExpr = fix_calls(main_expr, fn_names)
    let fns: FnDefList = fix_calls_fns(raw_fns, fn_names)

    var code: Array = array_new(0)
    var strings: Array = array_new(3)
    var fn_pcs: Dict<String, Int> = {}
    var patches_idx: Array = array_new(0)
    var patches_name: Array = array_new(3)
    var field_tbl: Dict<String, Int> = {}
    var field_next: Int = 0
    var var_tbl: Dict<String, Int> = {}
    var var_next: Int = 0

    var entry_sym: Dict<String, Int> = {}
    var entry_sym_str: Dict<String, Int> = {}
    var entry_next: Int = 0
    emit_expr(&code, &entry_sym, &entry_sym_str, &entry_next, &fn_pcs,
        &patches_idx, &patches_name, &strings,
        &field_tbl, &field_next, &var_tbl, &var_next, fixed_main)
    array_push(&code, 0)                                // HALT

    emit_fn_list(&code, &fn_pcs, &patches_idx, &patches_name,
        &strings, &field_tbl, &field_next,
        &var_tbl, &var_next, fns)

    let n: Int = array_len(patches_idx)
    var errors: Int = 0
    if n > 0 {
        resolve_one(&code, fn_pcs, patches_idx, patches_name, &errors, 0, n)
    }
    if errors > 0 {
        ""
    } else {
        serialize(strings, code, 0, 16)
    }
}

fn main() -> Int {
    let n: Int = args_count()
    if n < 3 {
        println_str("usage: emberc <input.em> <output.embc>")
        2
    } else {
        let in_path: String = args_get(1)
        let out_path: String = args_get(2)
        let src: String = read_file(in_path)
        let dir: String = dir_of(in_path)
        let text: String = compile_source(src, dir)
        if str_len(text) == 0 {
            1
        } else {
            write_file(out_path, text)
            0
        }
    }
}
