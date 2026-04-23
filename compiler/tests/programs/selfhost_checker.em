// 70_checker_v1.em — checker-in-Ember v1.
//
// A small typechecker for a subset of Ember, written in Ember.
// Complements the lexer (50) and parser (60) on the self-hosting
// path: we now have each of lex, parse, and check realized in
// Ember source, all running on the Rust tree-walker.
//
// Scope (v1):
//   Types:   Int, Bool, String, Unit, Never, Named, Inout, Fn
//   Exprs:   IntLit, BoolLit, StringLit, UnitLit, Var, BinOp,
//            Not, If, Let (imm+mut), Assign, Borrow, Call
//   Rules:   type equality via deep structural compare; inout
//            region propagation through Call (Rule 3);
//            reborrow of an inout binding via Borrow.
//
// Out of scope (v1):
//   match + patterns, records + sum types + variant ctor,
//   dict.entry / slot.insert, field access, closures,
//   exclusivity tracking (sigma). v2 can add exclusivity on
//   top of what's here without changing the shape.
//
// This file is a DEMO, not a pipeline. Test ASTs are
// constructed by hand via `elit`, `evar`, `eadd`, etc. We do
// not run the Ember-side parser on source to produce these —
// that's the obvious v2 consolidation, but it doubles the file
// size and blows the tree-walker's stack budget. v1 proves
// the checker logic is expressive enough to live in Ember;
// stitching it to the parser is an engineering follow-on.


// ═══ Core AST (subset of the parser's EExpr) ══════════════

type EExpr {
    case EInt(Int)
    case EBool(Bool)
    case EStr(String)
    case EUnit
    case EVar(String)
    case EBinOp(String, EExpr, EExpr)
    case ENot(EExpr)
    case EIf(EExpr, EExpr, EExpr)
    case ELet(Bool, String, EExpr, EExpr)      // mutable, name, value, body
    case ELetAnn(Bool, String, ETy, EExpr, EExpr)
    case EAssign(String, EExpr)
    case EBorrow(String)
    case ECall(String, EArgs)
}

type EArgs {
    case ANil
    case ACons(EExpr, EArgs)
}

// Source-level type annotations (same shape as parser's ETy).
type ETy {
    case TyInt
    case TyBool
    case TyStr
    case TyUnit
    case TyInout(ETy)
    case TyNamed(String)
}


// ═══ Checker-side types ═══════════════════════════════════
//
// EType is what type-checking produces as a result. It mirrors
// the source-level ETy but also carries a Never variant (used
// for throw/panic/unreachable paths — here just as a
// unification-with-anything shortcut) and an Fn variant for
// callable things.

type EType {
    case TInt
    case TBool
    case TStr
    case TUnit
    case TNever
    case TNamed(String)
    case TInout(EType)
    case TFn(ETypeList, EType)
}

type ETypeList {
    case TLNil
    case TLCons(EType, ETypeList)
}

type EtOpt {
    case EtSome(EType)
    case EtNone
}

type CheckResult {
    case Ok(EType)
    case Err(String)
}


// ═══ Environment ══════════════════════════════════════════

type EBinding = {
    name: String,
    ty: EType,
    mutable: Bool,
}

type EEnv {
    case EnvEmpty
    case EnvBind(EBinding, EEnv)
}

fn env_lookup(env: EEnv, name: String) -> EtOpt {
    match env {
        .EnvEmpty => EtOpt::EtNone,
        .EnvBind(b, rest) => if b.name == name {
            EtOpt::EtSome(b.ty)
        } else {
            env_lookup(rest, name)
        },
    }
}

fn env_is_mutable(env: EEnv, name: String) -> Bool {
    match env {
        .EnvEmpty => false,
        .EnvBind(b, rest) => if b.name == name {
            b.mutable
        } else {
            env_is_mutable(rest, name)
        },
    }
}

// Global function signatures.
type EFnSig = {
    name: String,
    params: ETypeList,
    ret: EType,
}

type EFnList {
    case FnEmpty
    case FnCons(EFnSig, EFnList)
}

fn fn_lookup(fns: EFnList, name: String) -> EtOpt {
    match fns {
        .FnEmpty => EtOpt::EtNone,
        .FnCons(f, rest) => if f.name == name {
            EtOpt::EtSome(EType::TFn(f.params, f.ret))
        } else {
            fn_lookup(rest, name)
        },
    }
}


// ═══ Type equality and pretty-printing ════════════════════

// Structural equality ignoring inout regions (we don't track
// regions at this stage — regions are a Rust-side concept; the
// Ember-side checker simplifies to shape-only equality).
// Never unifies with anything, matching the Rust checker's
// `structurally_eq` behaviour for polymorphic fallbacks.
fn types_eq(a: EType, b: EType) -> Bool {
    match a {
        .TNever => true,
        .TInt   => match b { .TNever => true, .TInt  => true, _ => false },
        .TBool  => match b { .TNever => true, .TBool => true, _ => false },
        .TStr   => match b { .TNever => true, .TStr  => true, _ => false },
        .TUnit  => match b { .TNever => true, .TUnit => true, _ => false },
        .TNamed(n) => match b {
            .TNever    => true,
            .TNamed(m) => n == m,
            _ => false,
        },
        .TInout(inner_a) => match b {
            .TNever          => true,
            .TInout(inner_b) => types_eq(inner_a, inner_b),
            _ => false,
        },
        .TFn(ps_a, r_a) => match b {
            .TNever       => true,
            .TFn(ps_b, r_b) => types_eq_list(ps_a, ps_b) && types_eq(r_a, r_b),
            _ => false,
        },
    }
}

fn types_eq_list(a: ETypeList, b: ETypeList) -> Bool {
    match a {
        .TLNil => match b { .TLNil => true, _ => false },
        .TLCons(x, xs) => match b {
            .TLCons(y, ys) => types_eq(x, y) && types_eq_list(xs, ys),
            _ => false,
        },
    }
}

fn show_type(t: EType) -> String {
    match t {
        .TInt         => "Int",
        .TBool        => "Bool",
        .TStr         => "String",
        .TUnit        => "()",
        .TNever       => "Never",
        .TNamed(n)    => n,
        .TInout(inner) => "inout " + show_type(inner),
        .TFn(ps, r)   => "fn(" + show_type_list(ps) + ") -> " + show_type(r),
    }
}

fn show_type_list(tl: ETypeList) -> String {
    match tl {
        .TLNil           => "",
        .TLCons(t, rest) => match rest {
            .TLNil => show_type(t),
            _      => show_type(t) + ", " + show_type_list(rest),
        },
    }
}

// Convert a source-level annotation (ETy) to a checker EType.
// Source writes `Int`/`Bool`/`String`/`()` and `inout T` and
// opaque names; we map each to its EType counterpart.
fn ety_to_etype(t: ETy) -> EType {
    match t {
        .TyInt          => EType::TInt,
        .TyBool         => EType::TBool,
        .TyStr          => EType::TStr,
        .TyUnit         => EType::TUnit,
        .TyInout(inner) => EType::TInout(ety_to_etype(inner)),
        .TyNamed(n)     => EType::TNamed(n),
    }
}


// ═══ The checker ══════════════════════════════════════════

fn check_expr(env: EEnv, fns: EFnList, e: EExpr) -> CheckResult {
    match e {
        .EInt(_)  => CheckResult::Ok(EType::TInt),
        .EBool(_) => CheckResult::Ok(EType::TBool),
        .EStr(_)  => CheckResult::Ok(EType::TStr),
        .EUnit    => CheckResult::Ok(EType::TUnit),

        .EVar(name) => match env_lookup(env, name) {
            .EtSome(ty) => CheckResult::Ok(ty),
            .EtNone     => CheckResult::Err("undefined: " + name),
        },

        .ENot(inner) => match check_expr(env, fns, inner) {
            .Err(m)   => CheckResult::Err(m),
            .Ok(ity)  => if types_eq(ity, EType::TBool) {
                CheckResult::Ok(EType::TBool)
            } else {
                CheckResult::Err("!: expected Bool, got " + show_type(ity))
            },
        },

        .EBinOp(op, l, r) => check_binop(env, fns, op, l, r),

        .EIf(cond, then_e, else_e) =>
            check_if(env, fns, cond, then_e, else_e),

        .ELet(mut, name, value, body) =>
            check_let(env, fns, mut, name, value, body),

        .ELetAnn(mut, name, ann, value, body) =>
            check_let_ann(env, fns, mut, name, ann, value, body),

        .EAssign(target, value) =>
            check_assign(env, fns, target, value),

        .EBorrow(name) => check_borrow(env, name),

        .ECall(f, args) => check_call(env, fns, f, args),
    }
}

fn check_binop(env: EEnv, fns: EFnList, op: String, l: EExpr, r: EExpr) -> CheckResult {
    match check_expr(env, fns, l) {
        .Err(m) => CheckResult::Err(m),
        .Ok(lt) => match check_expr(env, fns, r) {
            .Err(m) => CheckResult::Err(m),
            .Ok(rt) => {
                if op == "&&" || op == "||" {
                    if types_eq(lt, EType::TBool) && types_eq(rt, EType::TBool) {
                        CheckResult::Ok(EType::TBool)
                    } else {
                        CheckResult::Err(op + ": operands must be Bool")
                    }
                } else if op == "==" || op == "!=" {
                    if types_eq(lt, rt) {
                        CheckResult::Ok(EType::TBool)
                    } else {
                        CheckResult::Err(op + ": " + show_type(lt)
                            + " vs " + show_type(rt))
                    }
                } else if op == "<" || op == "<=" || op == ">" || op == ">=" {
                    if types_eq(lt, EType::TInt) && types_eq(rt, EType::TInt) {
                        CheckResult::Ok(EType::TBool)
                    } else {
                        CheckResult::Err(op + ": operands must be Int")
                    }
                } else if op == "+" {
                    // Int + Int or String + String.
                    if types_eq(lt, EType::TInt) && types_eq(rt, EType::TInt) {
                        CheckResult::Ok(EType::TInt)
                    } else if types_eq(lt, EType::TStr) && types_eq(rt, EType::TStr) {
                        CheckResult::Ok(EType::TStr)
                    } else {
                        CheckResult::Err("+: incompatible operands " + show_type(lt)
                            + ", " + show_type(rt))
                    }
                } else if op == "-" || op == "*" || op == "/" {
                    if types_eq(lt, EType::TInt) && types_eq(rt, EType::TInt) {
                        CheckResult::Ok(EType::TInt)
                    } else {
                        CheckResult::Err(op + ": operands must be Int")
                    }
                } else {
                    CheckResult::Err("unknown binop: " + op)
                }
            },
        },
    }
}

fn check_if(env: EEnv, fns: EFnList, cond: EExpr, then_e: EExpr, else_e: EExpr) -> CheckResult {
    match check_expr(env, fns, cond) {
        .Err(m) => CheckResult::Err(m),
        .Ok(ct) => {
            if !types_eq(ct, EType::TBool) {
                CheckResult::Err("if: condition must be Bool, got " + show_type(ct))
            } else {
                match check_expr(env, fns, then_e) {
                    .Err(m) => CheckResult::Err(m),
                    .Ok(tt) => match check_expr(env, fns, else_e) {
                        .Err(m) => CheckResult::Err(m),
                        .Ok(et) => {
                            if types_eq(tt, et) {
                                // Return the more specific one (prefer
                                // non-Never).
                                match tt {
                                    .TNever => CheckResult::Ok(et),
                                    _       => CheckResult::Ok(tt),
                                }
                            } else {
                                CheckResult::Err("if: branch types differ: "
                                    + show_type(tt) + " vs " + show_type(et))
                            }
                        },
                    },
                }
            }
        },
    }
}

fn check_let(env: EEnv, fns: EFnList, mut: Bool, name: String, value: EExpr, body: EExpr) -> CheckResult {
    match check_expr(env, fns, value) {
        .Err(m) => CheckResult::Err(m),
        .Ok(vt) => {
            let new_env = EEnv::EnvBind(
                EBinding(name: name, ty: vt, mutable: mut),
                env
            )
            check_expr(new_env, fns, body)
        },
    }
}

fn check_let_ann(env: EEnv, fns: EFnList, mut: Bool, name: String, ann: ETy, value: EExpr, body: EExpr) -> CheckResult {
    match check_expr(env, fns, value) {
        .Err(m) => CheckResult::Err(m),
        .Ok(vt) => {
            let ann_ty = ety_to_etype(ann)
            if types_eq(ann_ty, vt) {
                // Annotation wins if compatible (same rule as Rust
                // checker's Let case).
                let new_env = EEnv::EnvBind(
                    EBinding(name: name, ty: ann_ty, mutable: mut),
                    env
                )
                check_expr(new_env, fns, body)
            } else {
                CheckResult::Err("annotation on `" + name + "`: expected "
                    + show_type(ann_ty) + ", got " + show_type(vt))
            }
        },
    }
}

fn check_assign(env: EEnv, fns: EFnList, target: String, value: EExpr) -> CheckResult {
    match env_lookup(env, target) {
        .EtNone => CheckResult::Err("undefined: " + target),
        .EtSome(target_ty) => {
            if !env_is_mutable(env, target) {
                CheckResult::Err("not mutable: " + target)
            } else {
                match check_expr(env, fns, value) {
                    .Err(m) => CheckResult::Err(m),
                    .Ok(vt) => {
                        if types_eq(target_ty, vt) {
                            CheckResult::Ok(EType::TUnit)
                        } else {
                            CheckResult::Err("assign to `" + target
                                + "`: expected " + show_type(target_ty)
                                + ", got " + show_type(vt))
                        }
                    },
                }
            }
        },
    }
}

fn check_borrow(env: EEnv, name: String) -> CheckResult {
    match env_lookup(env, name) {
        .EtNone => CheckResult::Err("undefined: " + name),
        .EtSome(ty) => {
            // Three cases:
            //   1. Binding is an Inout already → reborrow (same type).
            //   2. Binding is a mutable value → fresh borrow (Inout T).
            //   3. Binding is an immutable value → reject.
            match ty {
                .TInout(inner) => CheckResult::Ok(EType::TInout(inner)),
                _ => if env_is_mutable(env, name) {
                    CheckResult::Ok(EType::TInout(ty))
                } else {
                    CheckResult::Err("cannot borrow immutable `" + name + "`")
                },
            }
        },
    }
}

fn check_call(env: EEnv, fns: EFnList, f: String, args: EArgs) -> CheckResult {
    match fn_lookup(fns, f) {
        .EtNone => CheckResult::Err("undefined fn: " + f),
        .EtSome(fn_ty) => match fn_ty {
            .TFn(param_tys, ret) =>
                check_call_args(env, fns, f, args, param_tys, ret),
            _ => CheckResult::Err("not callable: " + f),
        },
    }
}

fn check_call_args(env: EEnv, fns: EFnList, f: String, args: EArgs, param_tys: ETypeList, ret: EType) -> CheckResult {
    match check_args_match(env, fns, f, 1, args, param_tys) {
        .Err(m) => CheckResult::Err(m),
        .Ok(_)  => CheckResult::Ok(ret),
    }
}

// Walk args and param_tys in lockstep. Return CheckResult::Ok(TUnit)
// on successful match. Each arg's inferred type must equal the
// corresponding param type (via types_eq, which treats Never and
// inout-region-unifying as permissive).
fn check_args_match(env: EEnv, fns: EFnList, f: String, idx: Int, args: EArgs, params: ETypeList) -> CheckResult {
    match args {
        .ANil => match params {
            .TLNil => CheckResult::Ok(EType::TUnit),
            _ => CheckResult::Err("call `" + f + "`: too few arguments"),
        },
        .ACons(arg, more_args) => match params {
            .TLNil => CheckResult::Err("call `" + f + "`: too many arguments"),
            .TLCons(pty, more_params) => match check_expr(env, fns, arg) {
                .Err(m) => CheckResult::Err(m),
                .Ok(aty) => {
                    if types_eq(pty, aty) {
                        check_args_match(env, fns, f, idx + 1, more_args, more_params)
                    } else {
                        CheckResult::Err("call `" + f + "` arg " + int_to_str(idx)
                            + ": expected " + show_type(pty)
                            + ", got " + show_type(aty))
                    }
                },
            },
        },
    }
}


// ═══ AST construction helpers (for hand-built tests) ══════

fn elit(n: Int) -> EExpr     { EExpr::EInt(n) }
fn eblit(b: Bool) -> EExpr   { EExpr::EBool(b) }
fn eslit(s: String) -> EExpr { EExpr::EStr(s) }
fn eunit() -> EExpr          { EExpr::EUnit }
fn evar(name: String) -> EExpr { EExpr::EVar(name) }
fn eborrow(name: String) -> EExpr { EExpr::EBorrow(name) }
fn enot(e: EExpr) -> EExpr   { EExpr::ENot(e) }

fn ebinop(op: String, a: EExpr, b: EExpr) -> EExpr {
    EExpr::EBinOp(op, a, b)
}
fn eadd(a: EExpr, b: EExpr) -> EExpr { ebinop("+", a, b) }
fn eeq(a: EExpr, b: EExpr) -> EExpr  { ebinop("==", a, b) }
fn elt(a: EExpr, b: EExpr) -> EExpr  { ebinop("<", a, b) }

fn eif(c: EExpr, t: EExpr, el: EExpr) -> EExpr {
    EExpr::EIf(c, t, el)
}
fn elet(name: String, v: EExpr, body: EExpr) -> EExpr {
    EExpr::ELet(false, name, v, body)
}
fn evar_(name: String, v: EExpr, body: EExpr) -> EExpr {
    EExpr::ELet(true, name, v, body)
}
fn elet_ann(name: String, ann: ETy, v: EExpr, body: EExpr) -> EExpr {
    EExpr::ELetAnn(false, name, ann, v, body)
}
fn eassign(target: String, v: EExpr) -> EExpr {
    EExpr::EAssign(target, v)
}
fn ecall(f: String, args: EArgs) -> EExpr {
    EExpr::ECall(f, args)
}

fn args0() -> EArgs { EArgs::ANil }
fn args1(a: EExpr) -> EArgs { EArgs::ACons(a, EArgs::ANil) }
fn args2(a: EExpr, b: EExpr) -> EArgs {
    EArgs::ACons(a, EArgs::ACons(b, EArgs::ANil))
}

fn tys0() -> ETypeList { ETypeList::TLNil }
fn tys1(a: EType) -> ETypeList { ETypeList::TLCons(a, ETypeList::TLNil) }
fn tys2(a: EType, b: EType) -> ETypeList {
    ETypeList::TLCons(a, ETypeList::TLCons(b, ETypeList::TLNil))
}


// ═══ Driver ═══════════════════════════════════════════════

fn run(label: String, env: EEnv, fns: EFnList, e: EExpr) {
    match check_expr(env, fns, e) {
        .Ok(ty)   => println(label + " → " + show_type(ty)),
        .Err(msg) => println(label + " → ERR: " + msg),
    }
}

fn main() {
    // Shared: empty env, empty fn table, and a small fn table
    // that some tests use.
    let env0 = EEnv::EnvEmpty
    let fns0 = EFnList::FnEmpty

    // fn add(x: Int, y: Int) -> Int
    // fn is_positive(n: Int) -> Bool
    // fn inc(x: inout Int) -> ()
    let fns = EFnList::FnCons(
        EFnSig(name: "add", params: tys2(EType::TInt, EType::TInt), ret: EType::TInt),
        EFnList::FnCons(
            EFnSig(name: "is_positive", params: tys1(EType::TInt), ret: EType::TBool),
            EFnList::FnCons(
                EFnSig(name: "inc", params: tys1(EType::TInout(EType::TInt)), ret: EType::TUnit),
                EFnList::FnEmpty
            )
        )
    )

    println("── Accept cases ──")

    // 1. 2 + 3*4 : Int
    run("1. arithmetic         ", env0, fns0,
        eadd(elit(2), ebinop("*", elit(3), elit(4))))

    // 2. let x = 5; x + 1 : Int
    run("2. let + read         ", env0, fns0,
        elet("x", elit(5), eadd(evar("x"), elit(1))))

    // 3. if true { 10 } else { 20 } : Int
    run("3. if/else            ", env0, fns0,
        eif(eblit(true), elit(10), elit(20)))

    // 4. if 3 < 5 { "small" } else { "big" } : String
    run("4. if with comparison ", env0, fns0,
        eif(elt(elit(3), elit(5)), eslit("small"), eslit("big")))

    // 5. add(3, 4) : Int
    run("5. call add           ", env0, fns,
        ecall("add", args2(elit(3), elit(4))))

    // 6. is_positive(add(1, 2)) : Bool
    run("6. nested call        ", env0, fns,
        ecall("is_positive", args1(ecall("add", args2(elit(1), elit(2))))))

    // 7. var n = 0; inc(&n)  (body returns Unit)
    run("7. inout borrow+call  ", env0, fns,
        evar_("n", elit(0), ecall("inc", args1(eborrow("n")))))

    // 8. var n = 0; n = 5 (assign, Unit)
    run("8. assign             ", env0, fns0,
        evar_("n", elit(0), eassign("n", elit(5))))

    // 9. let x: Int = 5; x  (annotation, matches)
    run("9. annotation OK      ", env0, fns0,
        elet_ann("x", ETy::TyInt, elit(5), evar("x")))

    println("")
    println("── Reject cases ──")

    // R1. undefined variable
    run("R1. undefined var     ", env0, fns0,
        evar("missing"))

    // R2. if condition not Bool
    run("R2. if cond Int       ", env0, fns0,
        eif(elit(5), elit(1), elit(2)))

    // R3. branch types differ
    run("R3. if branch mismatch", env0, fns0,
        eif(eblit(true), elit(1), eslit("two")))

    // R4. arithmetic on incompatible types
    run("R4. int + string      ", env0, fns0,
        eadd(elit(3), eslit("x")))

    // R5. borrow of immutable
    run("R5. borrow immutable  ", env0, fns0,
        elet("n", elit(0), eborrow("n")))

    // R6. assign to immutable
    run("R6. assign to let     ", env0, fns0,
        elet("n", elit(0), eassign("n", elit(5))))

    // R7. call arity mismatch (add called with 1 arg)
    run("R7. call arity        ", env0, fns,
        ecall("add", args1(elit(3))))

    // R8. call arg type mismatch (add called with (Bool, Int))
    run("R8. call arg type     ", env0, fns,
        ecall("add", args2(eblit(true), elit(3))))

    // R9. unknown fn
    run("R9. unknown fn        ", env0, fns,
        ecall("ghost", args0()))

    // R10. annotation mismatch
    run("R10. annotation mism. ", env0, fns0,
        elet_ann("x", ETy::TyStr, elit(5), evar("x")))

    // R11. borrow of undefined
    run("R11. borrow undefined ", env0, fns0,
        eborrow("nope"))

    // R12. && on non-Bool
    run("R12. && on Int        ", env0, fns0,
        ebinop("&&", elit(1), elit(2)))
}
