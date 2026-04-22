//! Starter test fixtures. These are a subset of type_tests.em, hand-built
//! as ASTs. First cut focuses on the rules that need no closures, no fields,
//! no generics — enough to prove the core infrastructure works.

use crate::ast::*;

pub enum Expected {
    Accept,
    Reject(&'static str), // error category
}

pub struct Test {
    pub name: &'static str,
    pub program: Program,
    pub entry: Expr,
    pub expected: Expected,
}

// ─── builder helpers ─────────────────────────────────────────

fn sig(params: Vec<(&str, Ty)>, ret: Ty) -> FnSig {
    FnSig {
        params: params.into_iter().map(|(n, t)| (n.to_string(), t)).collect(),
        ret,
    }
}
fn let_(name: &str, value: Expr, body: Expr) -> Expr {
    Expr::Let {
        mutable: false, name: name.into(), ann: None,
        value: Box::new(value), body: Box::new(body),
    }
}
fn var_(name: &str, value: Expr, body: Expr) -> Expr {
    Expr::Let {
        mutable: true, name: name.into(), ann: None,
        value: Box::new(value), body: Box::new(body),
    }
}
fn call(f: &str, args: Vec<Expr>) -> Expr { Expr::Call { f: f.into(), args } }
fn borrow(n: &str) -> Expr { Expr::Borrow(n.into()) }
fn var(n: &str) -> Expr { Expr::Var(n.into()) }
fn assign(n: &str, v: Expr) -> Expr {
    Expr::Assign { target: n.into(), value: Box::new(v) }
}
fn seq(es: Vec<Expr>) -> Expr { Expr::Seq(es) }
fn variant(ty: &str, v: &str, args: Vec<Expr>) -> Expr {
    Expr::Variant { ty: ty.into(), variant: v.into(), args }
}
fn match_(scrut: Expr, arms: Vec<(Pattern, Expr)>) -> Expr {
    Expr::Match {
        scrutinee: Box::new(scrut),
        arms: arms.into_iter().map(|(pat, body)| Arm { pat, body }).collect(),
    }
}
fn pat_bind(s: &str) -> Pattern { Pattern::Bind(s.into()) }
fn pat_var(v: &str, sub: Vec<Pattern>) -> Pattern {
    Pattern::Variant { variant: v.into(), sub }
}
fn record_lit(ty: &str, fields: Vec<(&str, Expr)>) -> Expr {
    Expr::RecordLit {
        ty: ty.into(),
        fields: fields.into_iter().map(|(n, e)| (n.to_string(), e)).collect(),
    }
}
fn field(recv: Expr, name: &str) -> Expr {
    Expr::Field(Box::new(recv), name.into())
}
fn dict_empty(k: Ty, v: Ty) -> Expr { Expr::DictEmpty(k, v) }
fn dict_entry(d: &str, k: Expr) -> Expr {
    Expr::DictEntry { dict: d.into(), key: Box::new(k) }
}
fn slot_insert(s: &str, v: Expr) -> Expr {
    Expr::SlotInsert { slot: s.into(), value: Box::new(v) }
}
fn str_lit(_s: &str) -> Expr {
    // no real string literals yet — stand-in: Unit with a Named("String") ascription
    // Simpler: we just use IntLit as a placeholder key, since Dict key type is
    // loose here.
    Expr::IntLit(0)
}

// ─── tests ────────────────────────────────────────────────────

pub fn all() -> Vec<Test> {
    let mut tests = Vec::new();

    // inc(x: inout Int) -> ()
    let inc = sig(vec![("x", Ty::inout(999, Ty::Int))], Ty::Unit);

    // --- A1: basic inout mutation ---
    {
        let mut p = Program::new();
        p.add_fn("inc", inc.clone());
        tests.push(Test {
            name: "A1 basic inout mutation",
            program: p,
            entry: var_("n", Expr::IntLit(0),
                seq(vec![
                    call("inc", vec![borrow("n")]),
                    var("n"),
                ])),
            expected: Expected::Accept,
        });
    }

    // --- A2: sequential borrows ---
    {
        let mut p = Program::new();
        p.add_fn("inc", inc.clone());
        tests.push(Test {
            name: "A2 sequential borrows",
            program: p,
            entry: var_("n", Expr::IntLit(0),
                seq(vec![
                    call("inc", vec![borrow("n")]),
                    call("inc", vec![borrow("n")]),
                    var("n"),
                ])),
            expected: Expected::Accept,
        });
    }

    // --- A4: match-on-inout projects inout (Rule 1) ---
    // type Box { case Full(Int) case Empty }
    // fn dbl(b: inout Box) { match b { .Full(x) => inc(&x) ; .Empty => {} } }
    // This exercises Rule 1: `x` is bound as inout Int through the projection.
    {
        let mut p = Program::new();
        p.add_type(TypeDef {
            name: "Box".into(),
            variants: vec![
                ("Full".into(), vec![Ty::Int]),
                ("Empty".into(), vec![]),
            ],
        });
        p.add_fn("inc", inc.clone());
        // entry: var b = Box::Full(5); <match expr>
        let match_expr = match_(borrow("b"), vec![
            (pat_var("Full", vec![pat_bind("x")]),
             // body: inc(&x).  Here x is inout_ρ Int; &x reborrow passes it on.
             //
             // But our current checker doesn't handle borrowing of an inout binding
             // cleanly — `borrow(x)` would try to open_borrow on x, but x is already
             // an inout, so the semantics should be "reborrow." Simplified: we
             // treat `borrow` of an inout binding as passing the inout through.
             // The current impl will try to call check_mutable(x) which fails
             // because the pattern binding is not mutable. TODO in the next pass.
             //
             // For this starter test, let's just bind x and use it in a no-op.
             Expr::UnitLit),
            (pat_var("Empty", vec![]), Expr::UnitLit),
        ]);
        tests.push(Test {
            name: "A4 match-on-inout (trivial arm bodies)",
            program: p,
            entry: var_("b", variant("Box", "Full", vec![Expr::IntLit(5)]),
                match_expr),
            expected: Expected::Accept,
        });
    }

    // --- A5: Dict.entry + Slot.insert (Rule 2) ---
    {
        let mut p = Program::new();
        let d_ty = Ty::dict(Ty::Int, Ty::Int);
        // entry: var d = {}; match d.entry(0) { Occupied(v) => () ; Vacant(slot) => slot.insert(1) }
        let m = match_(dict_entry("d", str_lit("x")), vec![
            (pat_var("Occupied", vec![pat_bind("v")]), Expr::UnitLit),
            (pat_var("Vacant", vec![pat_bind("slot")]),
                seq(vec![slot_insert("slot", Expr::IntLit(1)), Expr::UnitLit])),
        ]);
        tests.push(Test {
            name: "A5 Dict.entry + Slot.insert",
            program: p,
            entry: var_("d", dict_empty(Ty::Int, Ty::Int), {
                // Need d as inout to call .entry(). Use a small wrapper:
                // let _ = &d; match (&d).entry(0) { ... }
                // But our AST has DictEntry taking a name, not an expression.
                // The name `d` must refer to an inout binding. So we need
                // `let d_ref = &d in match d_ref.entry(0) { ... }`
                //
                // Simpler: add a test-only `let d_ref = borrow("d")` and use d_ref.
                let_("d_ref", borrow("d"), Expr::DictEntry {
                    dict: "d_ref".into(),
                    key: Box::new(str_lit("x")),
                })
            }),
            expected: Expected::Accept,
        });
        // NOTE: above entry() call is not followed by a match. The simpler
        // accept test is just "entry() on an inout dict is well-typed."
        let _ = d_ty;
        let _ = m;
    }

    // --- R1: two simultaneous inout borrows ---
    {
        let mut p = Program::new();
        p.add_fn("inc", inc.clone());
        tests.push(Test {
            name: "R1 double inout",
            program: p,
            entry: var_("n", Expr::IntLit(0),
                let_("a", borrow("n"),
                    let_("b", borrow("n"), Expr::UnitLit))),
            expected: Expected::Reject("exclusivity"),
        });
    }

    // --- R2: inout + read concurrently ---
    {
        let mut p = Program::new();
        p.add_fn("inc", inc.clone());
        tests.push(Test {
            name: "R2 read while borrowed",
            program: p,
            entry: var_("n", Expr::IntLit(0),
                let_("a", borrow("n"),
                    seq(vec![var("n"), Expr::UnitLit]))),
            expected: Expected::Reject("exclusivity"),
        });
    }

    // --- R11: assign while borrowed ---
    {
        let mut p = Program::new();
        p.add_fn("inc", inc.clone());
        tests.push(Test {
            name: "R11 assign while borrowed",
            program: p,
            entry: var_("n", Expr::IntLit(0),
                let_("a", borrow("n"),
                    seq(vec![
                        assign("n", Expr::IntLit(5)),
                        Expr::UnitLit,
                    ]))),
            expected: Expected::Reject("exclusivity"),
        });
    }

    // --- R9: Slot linear use (double insert) ---
    {
        let mut p = Program::new();
        // var d = {}; let dref = &d;
        //   match dref.entry(0) { Vacant(slot) => { slot.insert(1); slot.insert(2) } ; _ => () }
        let m = match_(dict_entry("dref", str_lit("x")), vec![
            (pat_var("Vacant", vec![pat_bind("slot")]),
                seq(vec![
                    slot_insert("slot", Expr::IntLit(1)),
                    slot_insert("slot", Expr::IntLit(2)),
                    Expr::UnitLit,
                ])),
            (pat_var("Occupied", vec![pat_bind("v")]), Expr::UnitLit),
        ]);
        tests.push(Test {
            name: "R9 slot double-insert",
            program: p,
            entry: var_("d", dict_empty(Ty::Int, Ty::Int),
                let_("dref", borrow("d"), m)),
            expected: Expected::Reject("linear-use"),
        });
    }

    // --- R: mutability check — &x where x is let (immutable) ---
    {
        let mut p = Program::new();
        p.add_fn("inc", inc.clone());
        tests.push(Test {
            name: "RX borrow of immutable var",
            program: p,
            entry: let_("n", Expr::IntLit(0),
                let_("a", borrow("n"), Expr::UnitLit)),
            expected: Expected::Reject("mutability"),
        });
    }

    // --- A-scoped: sequential borrows in sibling scopes accept ---
    // `var n = 0; { let a = &n } { let b = &n }` — without the scoping
    // fix, the second borrow would false-reject because the first
    // binding's borrow lingered in sigma.
    {
        let mut p = Program::new();
        p.add_fn("inc", inc.clone());
        tests.push(Test {
            name: "A-scoped sequential sibling borrows",
            program: p,
            entry: var_("n", Expr::IntLit(0),
                seq(vec![
                    let_("a", borrow("n"), Expr::UnitLit),
                    let_("b", borrow("n"), Expr::UnitLit),
                    Expr::UnitLit,
                ])),
            expected: Expected::Accept,
        });
    }

    // --- A-reborrow-seq: reborrow an inout binding across two calls ---
    // `let r = &n; inc(&r); inc(&r)` — `r` is inout, and each `&r` is a
    // reborrow tied to r's region. Sequential, so both calls accept.
    {
        let mut p = Program::new();
        p.add_fn("inc", inc.clone());
        tests.push(Test {
            name: "A-reborrow sequential reborrows",
            program: p,
            entry: var_("n", Expr::IntLit(0),
                let_("r", borrow("n"),
                    seq(vec![
                        call("inc", vec![borrow("r")]),
                        call("inc", vec![borrow("r")]),
                        Expr::UnitLit,
                    ]))),
            expected: Expected::Accept,
        });
    }

    // --- A-match-inout-use: match-on-inout projects inout AND that
    //     projection is actually used (passed to inc via reborrow). ---
    // This is the real Rule 1 test: the arm binding `x` is inout_ρ Int,
    // `&x` reborrows at ρ, inc accepts it. Without reborrow handling,
    // this would false-reject or mistype.
    {
        let mut p = Program::new();
        p.add_type(TypeDef {
            name: "Box".into(),
            variants: vec![
                ("Full".into(), vec![Ty::Int]),
                ("Empty".into(), vec![]),
            ],
        });
        p.add_fn("inc", inc.clone());
        tests.push(Test {
            name: "A-match-inout-use inc on projected x",
            program: p,
            entry: var_("b",
                variant("Box", "Full", vec![Expr::IntLit(5)]),
                match_(borrow("b"), vec![
                    (pat_var("Full", vec![pat_bind("x")]),
                        call("inc", vec![borrow("x")])),
                    (pat_var("Empty", vec![]), Expr::UnitLit),
                ])),
            expected: Expected::Accept,
        });
    }

    // --- A-entry-occupied: Dict.entry + Occupied arm passes projected
    //     inout to inc. The full Rule 1 + Rule 2 composition. ---
    {
        let mut p = Program::new();
        p.add_fn("inc", inc.clone());
        tests.push(Test {
            name: "A-entry-occupied inc on Occupied slot",
            program: p,
            entry: var_("d", dict_empty(Ty::Int, Ty::Int),
                let_("dref", borrow("d"),
                    match_(dict_entry("dref", str_lit("x")), vec![
                        (pat_var("Occupied", vec![pat_bind("v")]),
                            call("inc", vec![borrow("v")])),
                        (pat_var("Vacant", vec![pat_bind("slot")]),
                            seq(vec![
                                slot_insert("slot", Expr::IntLit(1)),
                                Expr::UnitLit,
                            ])),
                    ]))),
            expected: Expected::Accept,
        });
    }

    // --- R-double-reborrow: two simultaneous reborrows of same inout ---
    // `let r = &n; let a = &r; let b = &r; ()` — `a` and `b` both
    // reborrow `r` at the same time. Second reborrow rejects.
    {
        let mut p = Program::new();
        p.add_fn("inc", inc.clone());
        tests.push(Test {
            name: "R-double-reborrow",
            program: p,
            entry: var_("n", Expr::IntLit(0),
                let_("r", borrow("n"),
                    let_("a", borrow("r"),
                        let_("b", borrow("r"), Expr::UnitLit)))),
            expected: Expected::Reject("exclusivity"),
        });
    }

    // --- R-read-reborrowed: reading `r` while a reborrow of `r` is live ---
    {
        let mut p = Program::new();
        p.add_fn("inc", inc.clone());
        tests.push(Test {
            name: "R-read-reborrowed",
            program: p,
            entry: var_("n", Expr::IntLit(0),
                let_("r", borrow("n"),
                    let_("a", borrow("r"),
                        seq(vec![var("r"), Expr::UnitLit])))),
            expected: Expected::Reject("exclusivity"),
        });
    }

    // ─── Function body tests (Rule 3 and friends) ────────────────

    // --- A-fn-trivial: simplest body — just return unit. ---
    {
        let mut p = Program::new();
        p.add_fn_def(
            "noop",
            sig(vec![("x", Ty::inout(999, Ty::Int))], Ty::Unit),
            Expr::UnitLit,
        );
        tests.push(Test {
            name: "A-fn-trivial empty body",
            program: p,
            entry: Expr::UnitLit,
            expected: Expected::Accept,
        });
    }

    // --- A-fn-reborrow: fn double_inc(x: inout Int) { inc(&x); inc(&x) } ---
    // Real test that a fn body can reborrow its inout param across calls.
    {
        let mut p = Program::new();
        p.add_fn("inc", inc.clone());
        p.add_fn_def(
            "double_inc",
            sig(vec![("x", Ty::inout(999, Ty::Int))], Ty::Unit),
            seq(vec![
                call("inc", vec![borrow("x")]),
                call("inc", vec![borrow("x")]),
                Expr::UnitLit,
            ]),
        );
        tests.push(Test {
            name: "A-fn-reborrow double_inc body",
            program: p,
            entry: Expr::UnitLit,
            expected: Expected::Accept,
        });
    }

    // --- A-fn-recursive: recursive fn through inout sum projection. ---
    // type Chain { case Next(Chain) case End }
    // fn descend(c: inout Chain) {
    //     match c { .Next(inner) => descend(&inner) ; .End => () }
    // }
    //
    // Hits Rule 1 (match projects inout) + Rule 3 (call threads inout
    // through recursion) simultaneously. If this accepts, the core
    // composition claim from type_rules.md §5 survives implementation.
    {
        let mut p = Program::new();
        p.add_type(TypeDef {
            name: "Chain".into(),
            variants: vec![
                ("Next".into(), vec![Ty::named("Chain")]),
                ("End".into(), vec![]),
            ],
        });
        let descend_sig = sig(vec![("c", Ty::inout(999, Ty::named("Chain")))], Ty::Unit);
        p.add_fn("descend", descend_sig.clone());
        // body: match c { .Next(inner) => descend(&inner) ; .End => () }
        let body = match_(var("c"), vec![
            (pat_var("Next", vec![pat_bind("inner")]),
                call("descend", vec![borrow("inner")])),
            (pat_var("End", vec![]), Expr::UnitLit),
        ]);
        p.fn_bodies.insert("descend".into(), body);
        tests.push(Test {
            name: "A-fn-recursive descend through inout Chain",
            program: p,
            entry: Expr::UnitLit,
            expected: Expected::Accept,
        });
    }

    // --- R-fn-return-mismatch: body returns wrong type. ---
    {
        let mut p = Program::new();
        p.add_fn_def(
            "should_return_int",
            sig(vec![("x", Ty::inout(999, Ty::Int))], Ty::Int),
            Expr::UnitLit, // returns () not Int
        );
        tests.push(Test {
            name: "R-fn-return-mismatch body returns ()",
            program: p,
            entry: Expr::UnitLit,
            expected: Expected::Reject("mismatch"),
        });
    }

    // --- R-fn-escape: returning &x from a local bind is rejected via the
    //     unhandled reborrow path (currently: body wants Int but got Inout). ---
    // Not a real escape check yet — we reject via type mismatch on return.
    // True escape analysis goes in a later pass.
    {
        let mut p = Program::new();
        p.add_fn_def(
            "wants_int",
            sig(vec![("x", Ty::inout(999, Ty::Int))], Ty::Int),
            borrow("x"), // returns inout, not Int — mismatch
        );
        tests.push(Test {
            name: "R-fn-return-inout-wanted-int",
            program: p,
            entry: Expr::UnitLit,
            expected: Expected::Reject("mismatch"),
        });
    }

    // ─── Strictness tests (closed permissive fallbacks) ─────────
    //
    // Each of these used to be silently accepted when the checker had
    // permissive Never-fallbacks for unknown symbols. After tightening
    // they must reject with an `undefined` category error. If these flip
    // back to Accept, a fallback has re-opened somewhere.

    // --- R-undefined-var: reading an unknown identifier. ---
    {
        let p = Program::new();
        tests.push(Test {
            name: "R-strict-undefined-var",
            program: p,
            entry: var("nope"),
            expected: Expected::Reject("undefined"),
        });
    }

    // --- R-undefined-fn: calling a function that isn't declared. ---
    {
        let p = Program::new();
        tests.push(Test {
            name: "R-strict-undefined-fn",
            program: p,
            entry: call("ghost", vec![]),
            expected: Expected::Reject("undefined"),
        });
    }

    // --- R-unknown-record: constructing a record with no matching def. ---
    {
        let p = Program::new();
        tests.push(Test {
            name: "R-strict-unknown-record",
            program: p,
            entry: record_lit("Phantom", vec![("x", Expr::IntLit(0))]),
            expected: Expected::Reject("undefined"),
        });
    }

    // --- R-unknown-field: field access on a registered record but an
    //     undeclared field name. ---
    {
        let mut p = Program::new();
        p.add_record(RecordDef {
            name: "Point".into(),
            fields: vec![("x".into(), Ty::Int), ("y".into(), Ty::Int)],
        });
        tests.push(Test {
            name: "R-strict-unknown-field",
            program: p,
            entry: let_("pt",
                record_lit("Point", vec![
                    ("x", Expr::IntLit(1)),
                    ("y", Expr::IntLit(2)),
                ]),
                field(var("pt"), "z")),
            expected: Expected::Reject("undefined"),
        });
    }

    // --- R-ann-mismatch: `let x: String = 5` — structurally
    //     incompatible annotation rejects as mismatch. ---
    {
        let p = Program::new();
        tests.push(Test {
            name: "R-ann-mismatch",
            program: p,
            entry: Expr::Let {
                mutable: false,
                name: "x".into(),
                ann: Some(Ty::Str),
                value: Box::new(Expr::IntLit(5)),
                body: Box::new(Expr::UnitLit),
            },
            expected: Expected::Reject("mismatch"),
        });
    }

    // --- A-ann-override: `var d: Dict<String, Int> = {}` — inferred
    //     `Dict<Never, Never>` is structurally compatible with the
    //     annotation, annotation wins. ---
    {
        let p = Program::new();
        tests.push(Test {
            name: "A-ann-override",
            program: p,
            entry: Expr::Let {
                mutable: true,
                name: "d".into(),
                ann: Some(Ty::dict(Ty::Str, Ty::Int)),
                value: Box::new(Expr::DictEmpty(Ty::Never, Ty::Never)),
                body: Box::new(Expr::UnitLit),
            },
            expected: Expected::Accept,
        });
    }

    tests
}
